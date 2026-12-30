#!/usr/bin/env python3
"""Writes src/tables.shiba: the character classes that BERT's tokenizer asks for.

Takes the data from Python's `unicodedata`: python3 gen/tables.py
"""
import os
import unicodedata


def ranges(wanted):
    found = []
    for code in range(0x110000):
        if wanted(unicodedata.category(chr(code))):
            if found and found[-1][1] == code - 1:
                found[-1][1] = code
            else:
                found.append([code, code])
    return found


def table(name, text, wanted):
    rows = "\n".join("    ({}, {}),".format(a, b) for a, b in ranges(wanted))
    return "/// {}\npub(package) static {}: &[(u32, u32)] = &[\n{}\n]\n".format(text, name, rows)


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    with open(os.path.join(here, "../src/tables.shiba"), "w", newline="\n") as out:
        out.write("//! Written by gen/tables.py from Unicode {}: ranges of code points, both ends\n"
                  "//! included.\n".format(unicodedata.unidata_version))
        out.write(table("OTHER", "Control, format and private use: `Cc`, `Cf` and `Co`.",
                        lambda c: c in ("Cc", "Cf", "Co")) + "\n")
        out.write(table("MARKS", "Marks that take no room: `Mn`.", lambda c: c == "Mn") + "\n")
        out.write(table("PUNCTUATION", "Punctuation: every `P*`.", lambda c: c[0] == "P") + "\n")
        out.write(table("NUMBERS", "Numbers that are neither digits nor letters: `No`.",
                        lambda c: c == "No"))


main()
