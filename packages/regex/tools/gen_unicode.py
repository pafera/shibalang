#!/usr/bin/env python3
"""Generate packages/regex/src/unicode.shiba.

The tables are the parts of Unicode that `\\d`, `\\w`, `\\s`, `(?i)` and
`\\p{…}` need. The engine carries ASCII as a 256-bit set and everything else
as lo/hi range pairs, so a table here is the range pairs of one property,
ASCII included: `add_range` puts the ASCII half in the bit set.

Run from the package directory, then format what it wrote:

    python3 tools/gen_unicode.py > src/unicode.shiba
    shibac fmt src/unicode.shiba

Categories and case folding come from Python's own unicodedata (Unicode 17.0
in CPython 3.14), so regenerating on a newer Python moves those tables to a
newer Unicode. Scripts and the binary properties are not in unicodedata, so
they come from the UCD files of the same version under tools/data/:
Scripts.txt, PropList.txt, DerivedCoreProperties.txt and emoji-data.txt.
"""

import os
import sys
import unicodedata

MAX = 0x110000
DATA_DIR = os.path.join(os.path.dirname(os.path.abspath(__file__)), "data")
DATA = os.path.join(DATA_DIR, "Scripts.txt")

# The binary properties are not in unicodedata, so they are read from these.
BINARY_FILES = ("PropList.txt", "DerivedCoreProperties.txt", "emoji-data.txt")

# Every binary property `\p{…}` knows: the UCD name, then the short alias the
# regex crate also accepts (None when it has none). `ASCII`, `Any` and
# `Assigned` are computed; the rest come from BINARY_FILES.
BINARY_PROPERTIES = [
    ("ASCII", None),
    ("ASCII_Hex_Digit", "AHex"),
    ("Alphabetic", "Alpha"),
    ("Any", None),
    ("Assigned", None),
    ("Bidi_Control", "Bidi_C"),
    ("Bidi_Mirrored", "Bidi_M"),
    ("Case_Ignorable", "CI"),
    ("Cased", None),
    ("Changes_When_Casefolded", "CWCF"),
    ("Changes_When_Casemapped", "CWCM"),
    ("Changes_When_Lowercased", "CWL"),
    ("Changes_When_Titlecased", "CWT"),
    ("Changes_When_Uppercased", "CWU"),
    ("Dash", None),
    ("Default_Ignorable_Code_Point", "DI"),
    ("Deprecated", "Dep"),
    ("Diacritic", "Dia"),
    ("Emoji", None),
    ("Emoji_Component", "EComp"),
    ("Emoji_Modifier", "EMod"),
    ("Emoji_Modifier_Base", "EBase"),
    ("Emoji_Presentation", "EPres"),
    ("Extended_Pictographic", "ExtPict"),
    ("Extender", "Ext"),
    ("Grapheme_Base", "Gr_Base"),
    ("Grapheme_Extend", "Gr_Ext"),
    ("Grapheme_Link", "Gr_Link"),
    ("Hex_Digit", "Hex"),
    ("IDS_Binary_Operator", "IDSB"),
    ("IDS_Trinary_Operator", "IDST"),
    ("ID_Continue", "IDC"),
    ("ID_Start", "IDS"),
    ("Ideographic", "Ideo"),
    ("Join_Control", "Join_C"),
    ("Logical_Order_Exception", "LOE"),
    ("Lowercase", "Lower"),
    ("Math", None),
    ("Noncharacter_Code_Point", "NChar"),
    ("Pattern_Syntax", "Pat_Syn"),
    ("Pattern_White_Space", "Pat_WS"),
    ("Prepended_Concatenation_Mark", "PCM"),
    ("Quotation_Mark", "QMark"),
    ("Radical", None),
    ("Regional_Indicator", "RI"),
    ("Sentence_Terminal", "STerm"),
    ("Soft_Dotted", "SD"),
    ("Terminal_Punctuation", "Term"),
    ("Unified_Ideograph", "UIdeo"),
    ("Uppercase", "Upper"),
    ("Variation_Selector", "VS"),
    ("White_Space", "WSpace"),
    ("XID_Continue", "XIDC"),
    ("XID_Start", "XIDS"),
]

_ucd = None


def ucd():
    """`{property name: merged ranges}` from BINARY_FILES."""
    global _ucd
    if _ucd is None:
        _ucd = {}
        for filename in BINARY_FILES:
            per = {}
            with open(os.path.join(DATA_DIR, filename), encoding="utf-8") as source:
                for line in source:
                    line = line.split("#", 1)[0].strip()
                    if not line:
                        continue
                    field, prop = line.split(";", 1)
                    prop = prop.split(";", 1)[0].strip()
                    low, _, high = field.strip().partition("..")
                    per.setdefault(prop, []).append(
                        (int(low, 16), int(high, 16) if high else int(low, 16))
                    )
            for prop, pairs in per.items():
                _ucd[prop] = merge(pairs)
    return _ucd


def code_points(pairs):
    """Every code point in `pairs`, as a set, for a per-code-point test."""
    out = set()
    for lo, hi in pairs:
        out.update(range(lo, hi + 1))
    return out


_code_point_sets = {}


def property_code_points(name):
    """The code points of binary property `name`, as a set."""
    if name not in _code_point_sets:
        _code_point_sets[name] = code_points(ucd()[name])
    return _code_point_sets[name]


def ranges_of(predicate):
    """The lo/hi pairs, above ASCII, where predicate is true."""
    out = []
    start = None
    for cp in range(0x80, MAX):
        if predicate(cp):
            if start is None:
                start = cp
        elif start is not None:
            out.append((start, cp - 1))
            start = None
    if start is not None:
        out.append((start, MAX - 1))
    return out


def all_ranges(predicate):
    """The lo/hi pairs, ASCII included, where predicate is true."""
    out = []
    start = None
    for cp in range(0, MAX):
        if predicate(cp):
            if start is None:
                start = cp
        elif start is not None:
            out.append((start, cp - 1))
            start = None
    if start is not None:
        out.append((start, MAX - 1))
    return out


def merge(pairs):
    """`pairs` sorted, with touching or overlapping ranges joined."""
    out = []
    for lo, hi in sorted(pairs):
        if out and lo <= out[-1][1] + 1:
            out[-1] = (out[-1][0], max(out[-1][1], hi))
        else:
            out.append((lo, hi))
    return out


def is_digit(cp):
    return unicodedata.category(chr(cp)) == "Nd"


# Python's str.isspace() also calls the C0 separators 1C-1F space, which
# Unicode does not, so White_Space comes from PropList.txt instead.
def is_space(cp):
    return cp in property_code_points("White_Space")


# \w is Alphabetic + M + Nd + Pc + Join_Control, which is what Rust's regex
# and PCRE use for a word character.
def is_word(cp):
    if cp in property_code_points("Alphabetic"):
        return True
    category = unicodedata.category(chr(cp))
    if category in ("Mn", "Mc", "Me", "Nd", "Pc"):
        return True
    return cp in (0x200C, 0x200D)


def emit_table(name, doc, pairs, first=False):
    if not first:
        print()
    print(f"/// {doc}")
    print(f"pub const {name}: [u32; {2 * len(pairs)}] = [")
    for lo, hi in pairs:
        print(f"    {lo},")
        print(f"    {hi},")
    print("]")


# The general categories, as Unicode names them. `\p{Lu}` and `\p{Uppercase_Letter}`
# are the same property, and `\p{L}` is the union of the five letter categories.
CATEGORY_NAMES = {
    "Lu": "Uppercase_Letter", "Ll": "Lowercase_Letter", "Lt": "Titlecase_Letter",
    "Lm": "Modifier_Letter", "Lo": "Other_Letter",
    "Mn": "Nonspacing_Mark", "Mc": "Spacing_Mark", "Me": "Enclosing_Mark",
    "Nd": "Decimal_Number", "Nl": "Letter_Number", "No": "Other_Number",
    "Pc": "Connector_Punctuation", "Pd": "Dash_Punctuation", "Ps": "Open_Punctuation",
    "Pe": "Close_Punctuation", "Pi": "Initial_Punctuation", "Pf": "Final_Punctuation",
    "Po": "Other_Punctuation",
    "Sm": "Math_Symbol", "Sc": "Currency_Symbol", "Sk": "Modifier_Symbol",
    "So": "Other_Symbol",
    "Zs": "Space_Separator", "Zl": "Line_Separator", "Zp": "Paragraph_Separator",
    "Cc": "Control", "Cf": "Format", "Cs": "Surrogate", "Co": "Private_Use",
    "Cn": "Unassigned",
    "L": "Letter", "M": "Mark", "N": "Number", "P": "Punctuation", "S": "Symbol",
    "Z": "Separator", "C": "Other",
}

MAJOR = {
    "L": ["Lu", "Ll", "Lt", "Lm", "Lo"],
    "M": ["Mn", "Mc", "Me"],
    "N": ["Nd", "Nl", "No"],
    "P": ["Pc", "Pd", "Ps", "Pe", "Pi", "Pf", "Po"],
    "S": ["Sm", "Sc", "Sk", "So"],
    "Z": ["Zs", "Zl", "Zp"],
    "C": ["Cc", "Cf", "Cs", "Co", "Cn"],
}


def normalised(name):
    """The spelling `\\p{…}` matches against: no `_`, `-` or space, lower case."""
    return "".join(ch for ch in name if ch not in "_- ").lower()


def read_scripts():
    """The script of every code point, from the UCD's Scripts.txt."""
    per = {}
    with open(DATA, encoding="utf-8") as source:
        for line in source:
            line = line.split("#", 1)[0].strip()
            if not line:
                continue
            field, name = line.split(";")
            name = name.strip()
            low, _, high = field.strip().partition("..")
            per.setdefault(name, []).append(
                (int(low, 16), int(high, 16) if high else int(low, 16))
            )
    return {name: merge(pairs) for name, pairs in per.items()}


def property_tables():
    r"""`(name, ranges, kind)` for every property `\p{…}` knows, ASCII included.

    The kind is 0 for a general category, 1 for a script and 2 for a binary
    property, which is what `\p{gc=…}` and `\p{sc=…}` check.
    """
    out = []
    categories = [unicodedata.category(chr(cp)) for cp in range(MAX)]
    sub = {}
    for code in CATEGORY_NAMES:
        if code in MAJOR:
            continue
        pairs = all_ranges(lambda cp, code=code: categories[cp] == code)
        sub[code] = pairs
        out.append((normalised(code), pairs, 0))
        out.append((normalised(CATEGORY_NAMES[code]), pairs, 0))
    for code, parts in MAJOR.items():
        pairs = merge([pair for part in parts for pair in sub[part]])
        out.append((normalised(code), pairs, 0))
        out.append((normalised(CATEGORY_NAMES[code]), pairs, 0))
    for name, pairs in read_scripts().items():
        out.append((normalised(name), pairs, 1))
    computed = {
        "ASCII": lambda cp: cp < 128,
        "Any": lambda cp: True,
        "Assigned": lambda cp: categories[cp] != "Cn",
        # A UnicodeData field rather than a derived property, so no UCD file
        # here carries it; unicodedata does.
        "Bidi_Mirrored": lambda cp: unicodedata.mirrored(chr(cp)),
    }
    tables = ucd()
    for name, alias in BINARY_PROPERTIES:
        if name in computed:
            pairs = all_ranges(computed[name])
        else:
            pairs = tables[name]
        out.append((normalised(name), pairs, 2))
        if alias is not None:
            out.append((normalised(alias), pairs, 2))
    return out


def emit_properties(tables):
    """One range pool, and a name table that points into it.

    A property and its long spelling share one entry in the pool, so the
    aliases cost a row each and no data.
    """
    pool = []
    seen = {}
    rows = []
    for name, pairs, kind in tables:
        key = id(pairs)
        if key not in seen:
            seen[key] = (len(pool) // 2, len(pairs))
            for lo, hi in pairs:
                pool.append(lo)
                pool.append(hi)
        start, count = seen[key]
        rows.append((name, start, count, kind))
    print()
    print("/// One Unicode property: its name, normalised (lower case, no `_`,")
    print("/// `-` or space), and where its ranges start.")
    print("pub struct Property {")
    print("    pub name: &'static str")
    print("    /// The index of its first `(lo, hi)` pair in `PROPERTY_RANGES`.")
    print("    pub start: usize")
    print("    /// How many pairs it has.")
    print("    pub count: usize")
    print("    /// 0 a general category, 1 a script, 2 a binary property.")
    print("    pub kind: u8")
    print("}")
    print()
    print("/// Every `(lo, hi)` pair of every property, ASCII included.")
    print(f"pub const PROPERTY_RANGES: [u32; {len(pool)}] = [")
    for value in pool:
        print(f"    {value},")
    print("]")
    print()
    print("/// The properties `\\p{…}` knows, sorted by name.")
    print(f"pub static PROPERTIES: [Property; {len(rows)}] = [")
    for name, start, count, kind in sorted(rows):
        print("    Property {")
        print(f'        name: "{name}",')
        print(f"        start: {start},")
        print(f"        count: {count},")
        print(f"        kind: {kind},")
        print("    },")
    print("]")


def case_fold_classes():
    """The simple case folding classes, as {lowest member: [members]}.

    Python's casefold() is the full mapping and lower() the simple one; a
    result longer than one char is a full-only mapping ("ss" for ß, "i" plus a
    dot for İ), which simple folding leaves alone. Taking both gets the S
    entries right (ẞ folds to ß) without folding ı to I, which only the
    Turkic mapping does.
    """
    parent = {}

    def find(cp):
        root = cp
        while parent.get(root, root) != root:
            root = parent[root]
        while parent.get(cp, cp) != root:
            parent[cp], cp = root, parent[cp]
        return root

    def union(a, b):
        ra, rb = find(a), find(b)
        if ra != rb:
            parent[max(ra, rb)] = min(ra, rb)

    for cp in range(MAX):
        if 0xD800 <= cp <= 0xDFFF:
            continue
        ch = chr(cp)
        for mapped in (ch.casefold(), ch.lower()):
            if len(mapped) == 1 and ord(mapped) != cp:
                parent.setdefault(cp, cp)
                parent.setdefault(ord(mapped), ord(mapped))
                union(cp, ord(mapped))
    classes = {}
    for cp in parent:
        classes.setdefault(find(cp), set()).add(cp)
    out = {}
    for members in classes.values():
        if len(members) > 1:
            out[min(members)] = sorted(members)
    return out


def emit_case_fold(classes):
    """`(class's lowest member, another member)` pairs, sorted by the first.

    One class is then contiguous, so the engine reads a class out with one
    binary search and a scan. ASCII is in here too: `(?i)s` has to find ſ, and
    `(?i)k` has to find the Kelvin sign.
    """
    pairs = []
    for rep in sorted(classes):
        for member in classes[rep]:
            if member != rep:
                pairs.append(rep)
                pairs.append(member)
    print()
    print("/// Simple case folding: `(a class's lowest member, another member)`")
    print("/// pairs, sorted by the first, so one class is contiguous.")
    print(f"pub const CASE_FOLD: [u32; {len(pairs)}] = [")
    for value in pairs:
        print(f"    {value},")
    print("]")


def case_tables():
    """`(code point, mapped)` for the simple lower and upper mappings.

    Python's `lower()`/`upper()` are the full mappings; a result of more than
    one char (`ß` upper-cases to `SS`, `İ` lower-cases to `i` plus a combining
    dot) is a full-only mapping, which a one-char `char` method cannot spell,
    so those code points keep themselves.
    """
    lower = []
    upper = []
    for cp in range(MAX):
        ch = chr(cp)
        low = ch.lower()
        up = ch.upper()
        if len(low) == 1 and ord(low) != cp:
            lower.append((cp, ord(low)))
        if len(up) == 1 and ord(up) != cp:
            upper.append((cp, ord(up)))
    return lower, upper


def case_full_tables():
    """`(code point, [mapped chars])` for the mappings longer than one char.

    A one-char `char` method cannot spell these: `ß` upper-cases to `SS`, and
    `İ` lower-cases to `i` plus a combining dot.
    """
    lower = []
    upper = []
    for cp in range(MAX):
        ch = chr(cp)
        low = ch.lower()
        up = ch.upper()
        if len(low) > 1:
            lower.append((cp, [ord(c) for c in low]))
        if len(up) > 1:
            upper.append((cp, [ord(c) for c in up]))
    return lower, upper


def emit_case_table(name, doc, stride, rows):
    print()
    print(f"/// {doc}")
    print(f"pub const {name}: [u32; {stride * len(rows)}] = [")
    for cp, mapped in rows:
        for value in [cp] + mapped + [0] * (stride - 1 - len(mapped)):
            print(f"    {value},")
    print("]")


def emit_class_table(name, doc, ranges):
    """The code points where a class starts and ends, in turn."""
    words = [word for lo, hi in ranges for word in (lo, hi + 1)]
    print(f"/// {doc}")
    print(f"pub const {name}: [u32; {len(words)}] = [")
    print("    " + ", ".join(str(word) for word in words))
    print("]")


def is_numeric(cp):
    return unicodedata.category(chr(cp)).startswith("N")


def emit_class_tables():
    """The std tables `char::is_alphabetic` and its like read."""
    for name, method, prop in (
        ("ALPHABETIC", "is_alphabetic", "Alphabetic"),
        ("LOWERCASE", "is_lowercase", "Lowercase"),
        ("UPPERCASE", "is_uppercase", "Uppercase"),
    ):
        doc = f"`char::{method}` beyond ASCII: where each run starts, and the code point after it."
        emit_class_table(name, doc, ranges_of(lambda cp, prop=prop: cp in property_code_points(prop)))
    doc = "`char::is_numeric` beyond ASCII, in the same form."
    emit_class_table("NUMERIC", doc, ranges_of(is_numeric))
    for name, prop in (("CASED", "Cased"), ("CASE_IGNORABLE", "Case_Ignorable")):
        doc = f"`{prop}` beyond ASCII, which decides where a sigma ends a word, in the same form."
        emit_class_table(name, doc, ranges_of(lambda cp, prop=prop: cp in property_code_points(prop)))


def emit_case_tables():
    """The std tables `char::to_lowercase` and `char::to_uppercase` read."""
    lower, upper = case_tables()
    lower_full, upper_full = case_full_tables()
    print("// ! The Unicode case mappings, for `char::to_lowercase` and")
    print("// ! `char::to_uppercase`, and the classes `char::is_alphabetic` and its like test.")
    print("// !")
    print("// ! Generated by packages/regex/tools/gen_unicode.py --std; do not edit")
    print("// ! by hand. Each table is `(code point, its mapping)` words sorted by")
    print("// ! code point, which one binary search reads. ASCII is in here too,")
    print("// ! so a caller needs no fast path of its own.")
    emit_case_table("LOWER", "The simple lower-case mapping.", 2, [(cp, [m]) for cp, m in lower])
    emit_case_table("UPPER", "The simple upper-case mapping.", 2, [(cp, [m]) for cp, m in upper])
    emit_case_table(
        "LOWER_FULL",
        "The full lower-case mappings: `code point, first, second`, second 0 when absent.",
        3,
        lower_full,
    )
    emit_case_table(
        "UPPER_FULL",
        "The full upper-case mappings: `code point, first, second, third`, 0 when absent.",
        4,
        upper_full,
    )


def main():
    if "--std" in sys.argv:
        emit_case_tables()
        emit_class_tables()
        return
    print("// ! Unicode tables for `\\d`, `\\w`, `\\s`, `(?i)` and `\\p{…}`.")
    print("// !")
    print("// ! Generated by tools/gen_unicode.py; do not edit by hand. A table")
    print("// ! holds lo/hi code-point pairs, which the engine keeps beside its")
    print("// ! 256-bit ASCII set; `PROPERTIES` names the `\\p{…}` tables and")
    print("// ! points into one shared range pool.")
    emit_table("DIGIT_RANGES", "The `\\d` ranges: the Nd category.", ranges_of(is_digit), True)
    emit_table("SPACE_RANGES", "The `\\s` ranges: the White_Space property.", ranges_of(is_space))
    emit_table("WORD_RANGES", "The `\\w` ranges: Alphabetic, M, Nd, Pc, Join_Control.", ranges_of(is_word))
    emit_case_fold(case_fold_classes())
    emit_properties(property_tables())


if __name__ == "__main__":
    main()
