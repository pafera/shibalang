"""Prepare pulldown-cmark 0.12.2 for `shibac import`: no tests, SIMD, serde or
program; the crates it uses written in.

    prepare.py <crates> <out>    # <crates> holds the unpacked .crate files
    shibac import <out> <package>
    shibac fix && shibac fmt     # in <package>; its `src` is this one's
"""
import pathlib
import re
import shutil
import sys

crates, out = map(pathlib.Path, sys.argv[1:3])
if out.exists():
    sys.exit(f"{out} exists")
SIMD = '#[cfg(all(target_arch = "x86_64", feature = "simd"))]\n'
SCALAR = '#[cfg(not(all(target_arch = "x86_64", feature = "simd")))]\n'


def read(path):
    return (crates / path).read_text(encoding="utf-8").replace("\r\n", "\n")


def close(text, at):
    """Past the `}` of the block that opens at or after `at`; no braces in strings there."""
    at = text.index("{", at)
    depth = 0
    while True:
        depth += {"{": 1, "}": -1}.get(text[at], 0)
        at += 1
        if depth == 0:
            return at


def swap(text, old, new):
    """`text` with every `old`, of which there is at least one, as `new`."""
    assert old in text, old
    return text.replace(old, new)


def cut_simd(text):
    """Drop what only the `simd` feature uses, and unwrap its alternative."""
    while (at := text.find(SIMD)) >= 0:
        text = text[:at] + text[close(text, at):].lstrip("\n")
    while (at := text.find(SCALAR)) >= 0:
        start = at + len(SCALAR)
        body = text[start:].lstrip()
        if body.startswith("{"):
            end = close(text, start)
            inner = text[text.index("{", start) + 1:end - 1].strip()
            text = text[:at] + inner + text[end:]
        else:
            text = text[:at] + text[start:]
    return text


root = "pulldown-cmark-0.12.2/src/"
(out / "src").mkdir(parents=True)
files = {}
for name in "entities firstpass html lib linklabel parse puncttable scanners strings tree utils".split():
    text = read(root + name + ".rs")
    # The tests are last in each file.
    text = re.split(r"\n#\[cfg\(test\)\]\nmod \w+ \{", text)[0].rstrip() + "\n"
    text = re.sub(r' *#\[cfg_attr\(feature = "serde", [^\n]*\]\n', "", text)
    files[name] = text

text = files["firstpass"]
files["firstpass"] = swap(cut_simd(text), 'br"\\|"', 'b"\\\\|"')
files["firstpass"] = swap(files["firstpass"], "use unicase::UniCase;", "use crate::fold::UniCase;\nuse crate::puncttable::{is_ascii_punctuation, is_punctuation};")

text = files["lib"]
text = re.sub(r"\A(?://[^\n]*\n|\n)*", "", text)
text = text[text.index("pub mod html;"):]
text = swap(text, "mod entities;\n", "mod entities;\nmod escape;\nmod fold;\nmod options;\n")
text = swap(text, "pub use crate::utils::*;", "pub use crate::options::Options;\npub use crate::utils::*;")
text = re.sub(r"/// Make sure `TagEnd` is no more.*?\(\)\];\n\n|/// Make sure `TagEnd` is no more.*?>\(\)\];\n\n", "", text, flags=re.S)
at = text.index("bitflags::bitflags! {")
flags = text[at:close(text, at)]
files["lib"] = text[:at].rstrip() + "\n"

# bitflags, written out.
fields = flags[flags.index("Options: u32 {") + len("Options: u32 {"):].rstrip("} \n")
names = re.findall(r"const (\w+) =", fields)
consts = re.sub(r"const (\w+) = ([^;]*);", r"pub const \1: Options = Options(\2);", fields)
consts = re.sub(r"\n    ", "\n", consts).strip("\n")
pairs = "\n".join(f'    ("{name}", Options::{name}),' for name in names)
files["options"] = f"""use std::fmt;
use std::ops;

/// The parser's extensions, off unless named: a set of flags.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Options(u32);

const NAMES: [(&str, Options); {len(names)}] = [
{pairs}
];

impl Options {{
{consts}

    pub(crate) fn has_gfm_footnotes(&self) -> bool {{
        self.contains(Options::ENABLE_FOOTNOTES) && !self.contains(Options::ENABLE_OLD_FOOTNOTES)
    }}
@METHODS@
}}
"""

text = files["strings"]
at = text.index('#[cfg(feature = "serde")]')
files["strings"] = text[:at] + text[close(text, at):].lstrip("\n")

text = swap(files["linklabel"], "use unicase::UniCase;", "use crate::fold::UniCase;")
text = swap(text, "use crate::scanners::{is_ascii_punctuation, is_ascii_whitespace, scan_eol};", "use crate::puncttable::is_ascii_punctuation;\nuse crate::scanners::{is_ascii_whitespace, scan_eol};")
files["linklabel"] = swap(text, "= UniCase<CowStr<'a>>;", "= UniCase<'a>;")

text = swap(files["parse"], "use unicase::UniCase;", "use crate::fold::UniCase;\nuse crate::puncttable::is_ascii_punctuation;")
text = swap(text, "use std::iter::FusedIterator;\n", "")
files["parse"] = re.sub(r"\nimpl<[^\n]*> FusedIterator for [^\n]*\{\}\n", "\n", text)

text = swap(files["scanners"], "use memchr::memchr;\n", "")
text = swap(text, "pub(crate) use crate::puncttable::", "use crate::puncttable::")
files["scanners"] = text + """
/// Where `byte` first is in `bytes`.
fn memchr(byte: u8, bytes: &[u8]) -> Option<usize> {
    let at = std::mem::find_byte(bytes, byte, 0);
    if at < bytes.len() {
        Some(at)
    } else {
        None
    }
}
"""

files["html"] = swap(files["html"], "use pulldown_cmark_escape::", "use crate::escape::")

text = read("pulldown-cmark-escape-0.11.0/src/lib.rs")
text = re.split(r"\n#\[cfg\(test\)\]\nmod \w+ \{", text)[0]
files["escape"] = cut_simd(text).rstrip() + "\n"

# unicase: only the folding table and equality of folded text.
table = read("unicase-2.10.0/src/unicode/map.rs")
table = table[table.index("pub fn lookup"):close(table, table.index("pub fn lookup"))]
table = swap(table, "x @ _ if", "x if")
files["fold"] = """use crate::strings::CowStr;
use std::hash::{Hash, Hasher};

/// Text that equals any other with the same Unicode case folding.
#[derive(Clone)]
pub(crate) struct UniCase<'a> {
    text: CowStr<'a>,
    folded: String,
}

impl<'a> UniCase<'a> {
    pub(crate) fn new(text: CowStr<'a>) -> UniCase<'a> {
        let folded = fold(&text);
        UniCase { text, folded }
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }
}

impl<'a> std::fmt::Debug for UniCase<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(&self.text, f)
    }
}

impl<'a> PartialEq for UniCase<'a> {
    fn eq(&self, other: &UniCase<'a>) -> bool {
        self.folded == other.folded
    }
}

impl<'a> Eq for UniCase<'a> {}

impl<'a> Hash for UniCase<'a> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.folded.hash(state);
    }
}

pub(crate) fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut folded = String::with_capacity(text.len());
    for c in text.chars() {
        match lookup(c) {
            Fold::One(a) => folded.push(a),
            Fold::Two(a, b) => {
                folded.push(a);
                folded.push(b);
            }
            Fold::Three(a, b, c) => {
                folded.push(a);
                folded.push(b);
                folded.push(c);
            }
        }
    }
    folded
}

enum Fold {
    One(char),
    Two(char, char),
    Three(char, char, char),
}

""" + table.replace("pub fn lookup", "fn lookup") + "\n"
files["parse"] = swap(files["parse"], "(k.as_ref(), v)", "(k.as_str(), v)")

# What of bitflags' methods a program calls.
files["options"] = files["options"].replace("@METHODS@", """
    /// No flag.
    pub const fn empty() -> Options {
        Options(0)
    }

    /// Every flag.
    pub const fn all() -> Options {
        Options(ALL)
    }

    pub const fn bits(&self) -> u32 {
        self.0
    }

    /// The flags of `bits`, or `None` if it has a bit that is none.
    pub const fn from_bits(bits: u32) -> Option<Options> {
        if bits & !ALL == 0 {
            Some(Options(bits))
        } else {
            None
        }
    }

    pub const fn from_bits_truncate(bits: u32) -> Options {
        Options(bits & ALL)
    }

    pub const fn from_bits_retain(bits: u32) -> Options {
        Options(bits)
    }

    /// The flag of this name.
    pub fn from_name(name: &str) -> Option<Options> {
        for (flag_name, flag) in NAMES {
            if flag_name == name {
                return Some(flag);
            }
        }
        None
    }

    pub const fn is_empty(&self) -> bool {
        self.0 == 0
    }

    pub const fn is_all(&self) -> bool {
        (self.0 & ALL) == ALL
    }

    pub const fn contains(&self, other: Options) -> bool {
        (self.0 & other.0) == other.0
    }

    pub const fn intersects(&self, other: Options) -> bool {
        (self.0 & other.0) != 0
    }

    pub fn insert(&mut self, other: Options) {
        self.0 |= other.0;
    }

    pub fn remove(&mut self, other: Options) {
        self.0 &= !other.0;
    }

    pub fn toggle(&mut self, other: Options) {
        self.0 ^= other.0;
    }

    pub fn set(&mut self, other: Options, on: bool) {
        if on {
            self.insert(other);
        } else {
            self.remove(other);
        }
    }

    pub const fn union(self, other: Options) -> Options {
        Options(self.0 | other.0)
    }

    pub const fn intersection(self, other: Options) -> Options {
        Options(self.0 & other.0)
    }

    pub const fn difference(self, other: Options) -> Options {
        Options(self.0 & !other.0)
    }

    pub const fn symmetric_difference(self, other: Options) -> Options {
        Options(self.0 ^ other.0)
    }

    pub const fn complement(self) -> Options {
        Options(!self.0 & ALL)
    }""")
bits = "0x1FFE"
files["options"] = files["options"].replace("const NAMES", f"const ALL: u32 = {bits};\n\nconst NAMES")
files["options"] += """
impl ops::BitOr for Options {
    type Output = Options;

    fn bitor(self, other: Options) -> Options {
        self.union(other)
    }
}

impl ops::BitOrAssign for Options {
    fn bitor_assign(&mut self, other: Options) {
        self.insert(other);
    }
}

impl ops::BitAnd for Options {
    type Output = Options;

    fn bitand(self, other: Options) -> Options {
        self.intersection(other)
    }
}

impl ops::BitAndAssign for Options {
    fn bitand_assign(&mut self, other: Options) {
        self.0 &= other.0;
    }
}

impl ops::BitXor for Options {
    type Output = Options;

    fn bitxor(self, other: Options) -> Options {
        self.symmetric_difference(other)
    }
}

impl ops::BitXorAssign for Options {
    fn bitxor_assign(&mut self, other: Options) {
        self.toggle(other);
    }
}

impl ops::Sub for Options {
    type Output = Options;

    fn sub(self, other: Options) -> Options {
        self.difference(other)
    }
}

impl ops::SubAssign for Options {
    fn sub_assign(&mut self, other: Options) {
        self.remove(other);
    }
}

impl ops::Not for Options {
    type Output = Options;

    fn not(self) -> Options {
        self.complement()
    }
}

impl fmt::Debug for Options {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // As bitflags has it: each flag with a bit not yet named, then the rest in hex.
        let mut names: Vec<String> = Vec::new();
        let mut left = self.0;
        for (name, flag) in NAMES {
            if self.contains(flag) && left & flag.0 != 0 {
                names.push(name.to_string());
                left &= !flag.0;
            }
        }
        if left != 0 {
            names.push(format!("{:#x}", left));
        }
        if names.is_empty() {
            names.push("0x0".to_string());
        }
        write!(f, "Options({})", names.join(" | "))
    }
}
"""

# What shiba does not accept, written another way.
text = files["firstpass"]
text = swap(text, "let lookup_table = &create_lut(&options);", "let lookup_table = create_lut(&options);")
text = swap(text, "FirstPass<'a, 'b>", "FirstPass<'a>")
text = swap(text, "impl<'a, 'b> FirstPass", "impl<'a> FirstPass")
text = swap(text, "lookup_table: &'b LookupTable", "lookup_table: LookupTable")
text = swap(
    text,
    "        let (final_ix, brk) = iterate_special_bytes(self.lookup_table,",
    "        let lookup_table = self.lookup_table;\n"
    "        let (final_ix, brk) = iterate_special_bytes(&lookup_table,",
)
at = text.index("            } else if let Some((indent, child, item)) = self\n")
end = text.index("                let after_marker_index", at)
text = text[:at] + """            } else if let Some((indent, cur)) = match self.definition_node() {
                Some(cur) => line_start
                    .scan_definition_list_definition_marker_with_indent(outer_indent)
                    .map(|indent| (indent, cur)),
                None => None,
            } {
                let Item { start, end, body } = self.tree[cur].item;
                match body {
                    ItemBody::Paragraph => {
                        let child = self.tree[cur].child;
                        self.tree[cur].item.body = ItemBody::DefinitionList(true);
                        let title_idx = self.tree.create_node(Item {
                            start,
                            end, // will get updated later if item not empty
                            body: ItemBody::DefinitionListTitle,
                        });
                        self.tree[title_idx].child = child;
                        self.tree[cur].child = Some(title_idx);
                        self.tree.push();
                    }
                    ItemBody::MaybeDefinitionListTitle => {
                        self.tree[cur].item.body = ItemBody::DefinitionListTitle;
                    }
                    ItemBody::DefinitionListDefinition(_) => {}
                    _ => unreachable!(),
                }
""" + text[end:]
text = swap(text, "    /// Tries to parse a reference label, which can be interrupted", """    /// The node before the cursor, if a definition list's marker can follow it.
    fn definition_node(&self) -> Option<TreeIndex> {
        if !self.options.contains(Options::ENABLE_DEFINITION_LIST) {
            return None;
        }
        let cur = self.tree.cur()?;
        match self.tree[cur].item.body {
            ItemBody::Paragraph
            | ItemBody::MaybeDefinitionListTitle
            | ItemBody::DefinitionListDefinition(_) => Some(cur),
            _ => None,
        }
    }

    /// Tries to parse a reference label, which can be interrupted""")
text = swap(text, "static BEGIN_TAGS: &[&[u8]; 4] = &", "const BEGIN_TAGS: [&[u8]; 4] = ")
text = swap(text, "static ST_BEGIN_TAGS: &[&[u8]; 3] = &", "const ST_BEGIN_TAGS: [&[u8]; 3] = ")
text = swap(text, "let mut node_to_repoint = None;", "let mut node_to_repoint: Option<TreeIndex> = None;")
text = swap(text, "backup.1.span = span_start..i;", "backup.1.span = (span_start..i);")
text = swap(text, """let attrs = attr_block_range_rel.and_then(|r| {
            parse_inside_attribute_block(
                &self.text[(header_start + r.start)..(header_start + r.end)],
            )
        });""", """let text = self.text;
        let attrs = match attr_block_range_rel {
            Some(r) => {
                parse_inside_attribute_block(&text[header_start + r.start..header_start + r.end])
            }
            None => None,
        };""")
text = swap(text, "!text_bytes[..tag_len].eq_ignore_ascii_case(beg_tag)", "!same_ignoring_case(&text_bytes[..tag_len], beg_tag)")
text = swap(text, """if let Some(ItemBody::DefinitionList(ref mut is_tight)) =
                    self.tree.peek_up().map(|cur| &mut self.tree[cur].item.body)
                {
                    if self.last_line_blank {
                        *is_tight = false;
                        self.last_line_blank = false;
                    }
                }""", """if let Some(cur) = self.tree.peek_up() {
                    if let ItemBody::DefinitionList(_) = self.tree[cur].item.body {
                        if self.last_line_blank {
                            self.tree[cur].item.body = ItemBody::DefinitionList(false);
                            self.last_line_blank = false;
                        }
                    }
                }""")
text = swap(text, """if let ItemBody::List(ref mut is_tight, _, _)
                | ItemBody::DefinitionList(ref mut is_tight) = self.tree[node_ix].item.body
                {
                    *is_tight = false;
                }""", """match self.tree[node_ix].item.body {
                    ItemBody::List(_, ch, start) => {
                        self.tree[node_ix].item.body = ItemBody::List(false, ch, start);
                    }
                    ItemBody::DefinitionList(_) => {
                        self.tree[node_ix].item.body = ItemBody::DefinitionList(false);
                    }
                    _ => {}
                }""")
text = swap(text, """if let ItemBody::List(ref mut is_tight, existing_ch, _) = self.tree[node_ix].item.body {
                if existing_ch == ch {
                    if self.last_line_blank {
                        *is_tight = false;""", """if let ItemBody::List(_, existing_ch, start) = self.tree[node_ix].item.body {
                if existing_ch == ch {
                    if self.last_line_blank {
                        self.tree[node_ix].item.body = ItemBody::List(false, existing_ch, start);""")
# std's `split_ascii_whitespace` splits at any Unicode whitespace, and its
# `char::is_ascii_whitespace` takes U+000B.
text = swap(
    text,
    "in inside_attr_block.split_ascii_whitespace() {",
    "in inside_attr_block.split(|c: char| matches!(c, ' ' | '\\t' | '\\n' | '\\x0c' | '\\r')).filter(|attr| !attr.is_empty()) {",
)
# shiba's `last` walks from the start, which is quadratic over a line.
text = swap(text, "s[..ix].chars().last()", "s[..ix].chars().next_back()")
# The closure over the special bytes becomes the loop that calls it.
head = "let (final_ix, brk) = iterate_special_bytes(&lookup_table, bytes, start, |ix, byte| {"
at = text.index(head)
tail = text.index("\n        });\n", at)
body = text[at + len(head):tail].replace("return LoopInstruction::", "break 'step LoopInstruction::")
assert "return" not in body
text = text[:at] + """let mut brk: Option<Item> = None;
        let mut ix = start;
        while ix < bytes_len {
            let byte = bytes[ix];
            if !lookup_table[byte as usize] {
                ix += 1;
                continue;
            }
            let step = 'step: loop {
                let step = """ + body.strip() + """;
                break 'step step;
            };
            match step {
                LoopInstruction::ContinueAndSkip(skip) => ix += skip + 1,
                LoopInstruction::BreakAtWith(end_ix, item) => {
                    ix = end_ix;
                    brk = item;
                    break;
                }
            }
        }
        let final_ix = ix;
""" + text[tail + len("\n        });\n"):]
at = text.index("/// This function walks the byte slices from the given index")
end = text.index("fn scalar_iterate_special_bytes")
end = close(text, text.index("\n{", end))
text = text[:at] + text[end:].lstrip("\n")
text = swap(text, "enum LoopInstruction<T>", "enum LoopInstruction")
text = swap(text, "BreakAtWith(usize, T)", "BreakAtWith(usize, Option<Item>)")
files["firstpass"] = text

text = files["html"]
text = re.sub(r'write!\(&mut self\.writer, "\{\}", (\w+)\)', r"self.writer.write_str(&\1.to_string())", text)
text = swap(text, 'write!(&mut self.writer, "[{}]", number)', 'self.writer.write_str(&format!("[{}]", number))')
text = swap(text, "write_html_fmt(s, iter).unwrap()", "HtmlWriter::new(iter, s).run().unwrap()")
text = swap(text, """pub fn write_html_io<'a, I, W>(writer: W, iter: I)""", """pub fn write_html_io<'a, I, W>(writer: &mut W, iter: I)""")
text = swap(text, "html::write_html_io(Cursor::new(&mut bytes), parser);", "html::write_html_io(&mut bytes, parser);")
text = swap(text, """pub fn write_html_fmt<'a, I, W>(writer: W, iter: I)""", """pub fn write_html_fmt<'a, I, W>(writer: &mut W, iter: I)""")
files["html"] = text

text = files["tree"]
at = text.index("impl<T> std::fmt::Debug for Tree<T>")
files["tree"] = text[:at] + text[close(text, text.index("{\n    fn fmt", at)):].lstrip("\n")

text = files["escape"]
text = re.sub(r"\n    fn write_fmt\(&mut self, args: Arguments\) -> [^\n;]*;", "", text)
while (at := text.find("    fn write_fmt(")) >= 0:
    text = text[:at].removesuffix("\n    #[inline]\n") + text[close(text, at) + 1:]
text = swap(text, "use std::fmt::{self, Arguments};", "use std::fmt;")
# `&mut W` is no writer itself, so both hold the reference.
text = swap(text, "pub struct IoWriter<W>(pub W);", "pub struct IoWriter<'a, W>(pub &'a mut W);")
text = swap(text, "impl<W> StrWrite for IoWriter<W>", "impl<'a, W> StrWrite for IoWriter<'a, W>")
text = swap(text, "pub struct FmtWriter<W>(pub W);", "pub struct FmtWriter<'a, W>(pub &'a mut W);")
text = swap(text, "impl<W> StrWrite for FmtWriter<W>", "impl<'a, W> StrWrite for FmtWriter<'a, W>")
files["escape"] = swap(text, "#[derive(Debug)]\n", "")

text = files["strings"]
text = swap(text, "#[derive(Debug, Clone, Copy, Eq)]", "#[derive(Debug, Clone, Copy)]")
text = swap(text, "impl std::cmp::PartialEq<InlineStr> for InlineStr {", "impl Eq for InlineStr {}\n\nimpl PartialEq for InlineStr {")
text = swap(text, "#[derive(Debug, Eq)]", "#[derive(Debug)]")
text = swap(text, "impl<'a> std::cmp::PartialEq<CowStr<'a>> for CowStr<'a> {", "impl<'a> Eq for CowStr<'a> {}\n\nimpl<'a> PartialEq for CowStr<'a> {")
text = swap(text, ".into_boxed_str()", "")
text = swap(text, "Boxed(Box<str>)", "Boxed(String)")
text = swap(text, "InlineStr::try_from(&**s)", "InlineStr::try_from(s.as_str())")
text = swap(text, "CowStr::Boxed(b) => b.into(),", "CowStr::Boxed(b) => b,")
at = text.index("impl<'a> From<CowStr<'a>> for String {")
text = text[:at] + text[close(text, at):].lstrip("\n")
at = text.index("impl<'a> From<CowStr<'a>> for Cow<'a, str> {")
text = text[:at] + text[close(text, at):].lstrip("\n")
at = text.index("impl<'a> From<Cow<'a, char>> for CowStr<'a> {")
text = text[:at] + text[close(text, at):].lstrip("\n")
text = swap(text, "///\n/// It is three words long.\n", "")
files["strings"] = text
files["utils"] = swap(files["utils"], "string_buf.into_boxed_str()", "string_buf")
files["utils"] = swap(files["utils"], "#[derive(Debug)]\n", "")

text = files["parse"]
text = swap(text, """matches!(item.body, |ItemBody::TableHead| ItemBody::TableRow
                    | ItemBody::TableCell)""", "matches!(item.body, ItemBody::TableHead | ItemBody::TableRow | ItemBody::TableCell)")
text = swap(text, "        let mut prev = None;", "        let mut prev: Option<TreeIndex> = None;")
text = swap(text, "self.allocs.cows[footref.0].to_owned()", "self.allocs.cows[footref.0].clone()")
at = text.index("        let (link_type, url, title) = self\n            .allocs\n            .refdefs")
end = text.index("        // Limit expansion from link references.", at)
text = text[:at] + """        let found = match self.allocs.refdefs.get(&link_label) {
            Some(def) => Some((
                def.dest.clone(),
                match &def.title {
                    Some(title) => title.clone(),
                    None => "".into(),
                },
            )),
            None => None,
        };
        let (link_type, url, title) = match found {
            Some((url, title)) => (link_type, url, title),
            None => {
                let callback = self.broken_link_callback.as_mut()?;
                let broken_link = BrokenLink { span, link_type, reference: link_label };
                let (url, title) = callback.handle_broken_link(broken_link)?;
                (link_type.to_unknown(), url, title)
            }
        };

""" + text[end:]
for name in "RefDefs", "FootnoteDefs":
    text = swap(text, f"impl<'input, 'b, 's> {name}<'input>\nwhere\n    's: 'b,\n{{", f"impl<'input> {name}<'input> {{")
text = swap(text, "pub fn get(&'s self, key: &'b str) -> Option<&'b LinkDef<'input>>", "pub fn get<'s>(&'s self, key: &str) -> Option<&'s LinkDef<'input>>")
text = swap(text, "self.0.get(&UniCase::new(key.into()))", "let key = UniCase::new(key.to_string().into());\n        self.0.get(&key)")
text = swap(text, "pub fn iter(&'s self)", "pub fn iter<'s>(&'s self)")
text = swap(text, "pub fn contains(&'s self, key: &'b str)", "pub fn contains(&self, key: &str)")
text = swap(text, "self.0.contains_key(&UniCase::new(key.into()))", "let key = UniCase::new(key.to_string().into());\n        self.0.contains_key(&key)")
text = swap(text, "pub fn get_mut(&'s mut self, key: CowStr<'input>) -> Option<&'s mut FootnoteDef>", "pub fn get_mut(&mut self, key: CowStr<'input>) -> Option<&mut FootnoteDef>")
text = swap(text, """let inline_html = next.and_then(|next_ix| {
                            self.scan_inline_html(
                                block_text.as_bytes(),
                                self.tree[next_ix].item.start,
                            )
                        });""", """let inline_html = match next {
                            Some(next_ix) => {
                                let start = self.tree[next_ix].item.start;
                                self.scan_inline_html(block_text.as_bytes(), start)
                            }
                            None => None,
                        };""")
text = swap(text, """scan_link_label(
                                        &self.tree,
                                        &self.text[label_start..label_end],
                                        self.options.contains(Options::ENABLE_FOOTNOTES),
                                        self.options.has_gfm_footnotes(),
                                    )
                                    .map(|(ix, label)| (label, label_start + ix))
                                    .filter(|(_, end)| *end == label_end)
""", """match scan_link_label(
                                        &self.tree,
                                        &self.text[label_start..label_end],
                                        self.options.contains(Options::ENABLE_FOOTNOTES),
                                        self.options.has_gfm_footnotes(),
                                    ) {
                                        Some((ix, label)) if label_start + ix == label_end => {
                                            Some((label, label_end))
                                        }
                                        _ => None,
                                    }
""")
# What a closure returns is taken to borrow the closure.
text = swap(text, "        self(link)\n", "        let (url, title) = self(link)?;\n        Some((url.into_static(), title.into_static()))\n")
# `Range` has no `Debug`.
text = swap(text, "&self.broken_link_callback.as_ref().map(|_| ..)", "&self.broken_link_callback.as_ref().map(|_| Dots(String::new(), String::new()))")
text = swap(text, "#[derive(Debug)]\npub struct BrokenLink<'a>", "pub struct BrokenLink<'a>")
text = swap(text, "#[derive(Clone, Debug)]\npub struct LinkDef<'a>", "#[derive(Clone)]\npub struct LinkDef<'a>")
text += """
/// Shows a range as Rust does.
struct Dots(String, String);

impl std::fmt::Debug for Dots {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}..{}", self.0, self.1)
    }
}

fn dots(range: &Range<usize>) -> Dots {
    Dots(range.start.to_string(), range.end.to_string())
}

impl<'a> std::fmt::Debug for BrokenLink<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BrokenLink")
            .field("span", &dots(&self.span))
            .field("link_type", &self.link_type)
            .field("reference", &self.reference)
            .finish()
    }
}

impl<'a> std::fmt::Debug for LinkDef<'a> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LinkDef")
            .field("dest", &self.dest)
            .field("title", &self.title)
            .field("span", &dots(&self.span))
            .finish()
    }
}
"""
files["parse"] = text

text = files["scanners"]
text = swap(text, "prefix.eq_ignore_ascii_case(tag)", "same_ignoring_case(prefix, tag)")
text = swap(text, """    scan_uri(text, start_ix)
        .map(|(bytes, uri)| (bytes, uri, LinkType::Autolink))
        .or_else(|| scan_email(text, start_ix).map(|(bytes, uri)| (bytes, uri, LinkType::Email)))
""", """    if let Some((bytes, uri)) = scan_uri(text, start_ix) {
        return Some((bytes, uri, LinkType::Autolink));
    }
    let (bytes, uri) = scan_email(text, start_ix)?;
    Some((bytes, uri, LinkType::Email))
""")
files["scanners"] = text + """
/// Whether two texts are equal but for the case of ASCII letters.
pub(crate) fn same_ignoring_case(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && (0..a.len()).all(|i| a[i].eq_ignore_ascii_case(&b[i]))
}
"""

text = files["lib"]
text = swap(text, """                id: id.map(|s| s.into_static()),
                classes: classes.into_iter().map(|s| s.into_static()).collect(),
                attrs: attrs
                    .into_iter()
                    .map(|(k, v)| (k.into_static(), v.map(|s| s.into_static())))
                    .collect(),
""", """                id: static_option(id),
                classes: static_classes(classes),
                attrs: static_attrs(attrs),
""")
files["lib"] = text + """
fn static_option(text: Option<CowStr<'_>>) -> Option<CowStr<'static>> {
    match text {
        Some(text) => Some(text.into_static()),
        None => None,
    }
}

fn static_classes(classes: Vec<CowStr<'_>>) -> Vec<CowStr<'static>> {
    let mut out: Vec<CowStr<'static>> = Vec::with_capacity(classes.len());
    for class in classes {
        out.push(class.into_static());
    }
    out
}

type Attrs<'a> = Vec<(CowStr<'a>, Option<CowStr<'a>>)>;

fn static_attrs(attrs: Attrs<'_>) -> Attrs<'static> {
    let mut out: Attrs<'static> = Vec::with_capacity(attrs.len());
    for (key, value) in attrs {
        out.push((key.into_static(), static_option(value)));
    }
    out
}
"""

for name, text in files.items():
    text = re.sub(r"(?m)^(\s*///.*)\bpulldown_cmark_escape::", r"\1", text)
    text = re.sub(r"(?m)^(\s*///.*)\bpulldown_cmark::", r"\1rs_pulldown_cmark::", text)
    (out / "src" / (name + ".rs")).write_text(text, encoding="utf-8", newline="\n")
(out / "Cargo.toml").write_text('[package]\nname = "rs_pulldown_cmark"\nversion = "0.1.0"\nedition = "2021"\n')
