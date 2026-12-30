#!/usr/bin/env python3
"""Writes src/tables.shiba: the character classes that BERT's tokenizer asks for.

python3 gen/tables.py UnicodeData.txt

The file is https://www.unicode.org/Public/8.0.0/ucd/UnicodeData.txt: the tables of the crate
`unicode_categories`, which `tokenizers` uses, are of Unicode 8.0. What is a letter in a `\\w` is
newer there, so `NUMBERS` comes from Python's `unicodedata`.
"""
import os
import sys
import unicodedata


def read(path):
    """The category of each code point in UnicodeData.txt."""
    found = {}
    first = None
    with open(path) as lines:
        for line in lines:
            code, name, category = line.split(";")[:3]
            code = int(code, 16)
            if name.endswith(", First>"):
                first = code
                continue
            start = code if first is None else first
            first = None
            for each in range(start, code + 1):
                found[each] = category
    return found


def ranges(category, wanted):
    found = []
    for code in range(0x110000):
        if wanted(category(code)):
            if found and found[-1][1] == code - 1:
                found[-1][1] = code
            else:
                found.append([code, code])
    return found


def table(name, text, category, wanted):
    rows = "\n".join("    ({}, {}),".format(a, b) for a, b in ranges(category, wanted))
    return "/// {}\npub(package) static {}: &[(u32, u32)] = &[\n{}\n]\n".format(text, name, rows)


def main():
    old = read(sys.argv[1])
    here = os.path.dirname(os.path.abspath(__file__))

    def was(code):
        return old.get(code, "Cn")

    with open(os.path.join(here, "../src/tables.shiba"), "w", newline="\n") as out:
        out.write("//! Written by gen/tables.py from Unicode 8.0.0, and `NUMBERS` from {}: ranges of\n"
                  "//! code points, both ends included.\n".format(unicodedata.unidata_version))
        out.write(table("OTHER", "Control, format and private use: `Cc`, `Cf` and `Co`.", was,
                        lambda c: c in ("Cc", "Cf", "Co")) + "\n")
        out.write(table("MARKS", "Marks that take no room: `Mn`.", was, lambda c: c == "Mn") + "\n")
        out.write(table("PUNCTUATION", "Punctuation: every `P*`.", was, lambda c: c[0] == "P") + "\n")
        out.write(table("NUMBERS", "Numbers that are neither digits nor letters: `No`.",
                        lambda code: unicodedata.category(chr(code)), lambda c: c == "No"))


main()
