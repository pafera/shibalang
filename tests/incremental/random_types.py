#!/usr/bin/env python3
"""Seeded random edits to the types of a small program, each build against a clean one.

    python3 tests/incremental/random_types.py <shibac> [--seed S] [--edits N] [--dependency] [--release] [--keep]

The program is a line of types that hold one another, and a `main` that only names the first:
it makes, clones, compares, prints and drops one, also through generic functions, a closure, an
`Rc` and a `dyn`. Each edit changes one type: what a field holds and in which container, a
field or variant more or less, a `Drop` or a hand-written `Clone` added or removed. Most edits
leave the number of definitions as it is, as one that does not is always collected whole: an
unused field holds a `()`, and a type without a `Drop` has a like impl of another trait. Then the
package is built on what the last build left, and a copy of it from nothing. Both must build,
and print the same: each `drop` prints a line, so one that is not run is found too. Every other
build runs under SHIBA_MONO_VERIFY=1, which compares what was collected.

Above a quarter of the instances to collect again the compiler collects them all, which hides
what a part would miss: so the program has many functions that no edit touches, and the test
fails if too few builds were partial.

Exits 1 at the first difference, printing the seed, the edit and both outputs.
"""

import argparse
import os
import random
import shutil
import subprocess
import sys
import tempfile
import time

LEAVES = {"i64": "7", "u8": "3", "bool": "true", "String": '"s".to_string()', "&'static str": '"r"', "Vec<i64>": "vec![1, 2]"}
# A container: its type around `{}`, and a value around the value in it.
CONTAINERS = {
    "bare": ("{}", "{}"),
    "option": ("Option<{}>", "Some({})"),
    "none": ("Option<Box<{}>>", "None"),
    "box": ("Box<{}>", "Box::new({})"),
    "boxed": ("Option<Box<{}>>", "Some(Box::new({}))"),
    "vec": ("Vec<{}>", "vec![{}]"),
    "empty": ("Vec<{}>", "Vec::new()"),
    "rc": ("Arc<{}>", "Arc::new({})"),
    "pair": ("({}, u8)", "({}, 1)"),
    "array": ("[{}; 1]", "[{}]"),
    "wrap": ("Wrap<{}>", "Wrap {{ inner: {} }}"),
    "unit": ("()", "()"),
}

MAIN = """mod still
mod types

use std::fmt::Debug
use std::rc::Rc
use std::sync::Mutex
use types::*

trait Show {
    fn show(&self) -> String
}

impl<T: Debug> Show for T {
    fn show(&self) -> String {
        format!("{self:?}")
    }
}

trait Base {
    fn base(&self) -> usize
}

trait Over: Base {
    fn over(&self) -> String
}

impl<T: Debug> Base for T {
    fn base(&self) -> usize {
        std::mem::size_of::<T>()
    }
}

impl<T: Debug> Over for T {
    fn over(&self) -> String {
        format!("over {self:?}")
    }
}

const NONE: Option<T0> = None

static HELD: Mutex<Option<T1>> = Mutex::new(None)

fn twice<T: Clone>(value: &T) -> (T, T) {
    (value.clone(), value.clone())
}

fn same<T: PartialEq>(left: &T, right: &T) -> bool {
    left == right
}

fn boxed<T: Debug + 'static>(value: T) -> Box<dyn Show> {
    Box::new(value)
}

fn main() {
    let value = make0()
    println("{}", value.show())
    let (left, right) = twice(&value)
    println("{}", same(&left, &right))
    drop(left)
    println("left")
    let held = fn() -> bool { same(&right, &value) }
    println("{}", held())
    let object = boxed(make0())
    println("{}", object.show())
    drop(object)
    println("object")
    let shared = Rc::new(make0())
    let many = vec![shared.clone(), shared]
    println("{}", many.len())
    drop(many)
    println("many")
    println("{}", std::mem::needs_drop::<T0>())
    let over: Box<dyn Over> = Box::new(make2())
    println("{}", over.over())
    let base: Box<dyn Base> = over
    println("{}", base.base())
    drop(base)
    println("base")
    println("{}", NONE.is_none())
    println("{}", HELD.lock().unwrap().replace(make1()).is_none())
    drop(HELD.lock().unwrap().take())
    println("held")
    let row: Vec<T3> = (0..2).map(|_| make3()).collect()
    let sizes: Vec<usize> = row.iter().filter(|one| same(*one, *one)).map(|one| std::mem::size_of_val(one)).collect()
    println("{sizes:?}")
    drop(row)
    println("row")
    let none: Vec<Hub> = Vec::new()
    println("{}", none.len())
    println("{}", still::all())
}
"""

STILL = "".join(f"fn still{i}() -> i64 {{\n    {i}\n}}\n\n" for i in range(1500))
STILL += "pub fn all() -> i64 {\n    let mut sum = 0\n" + "".join(f"    sum += still{i}()\n" for i in range(1500)) + "    sum\n}\n"


class Type:
    def __init__(self, at, count, rng):
        self.at = at
        self.count = count
        self.enum = rng.random() < 0.3
        self.drops = rng.random() < 0.3
        self.clones = False
        self.fields = [self.field(rng, chain=True), self.field(rng), ("unit", "i64")]

    def field(self, rng, chain=False):
        """(container, what is in it): the next type for the first field, so the line holds."""
        last = self.at == self.count - 1
        inner = rng.choice(sorted(LEAVES)) if last or not chain and rng.random() < 0.5 else (
            self.at + 1 if chain else rng.randrange(self.at + 1, self.count)
        )
        return (rng.choice(sorted(CONTAINERS)), inner)

    def parts(self):
        for container, inner in self.fields:
            kind, value = CONTAINERS[container]
            name = f"T{inner}" if isinstance(inner, int) else inner
            made = f"make{inner}()" if isinstance(inner, int) else LEAVES[inner]
            yield kind.format(name), value.format(made)

    def text(self):
        me = f"T{self.at}"
        parts = list(self.parts())
        derives = "Debug, PartialEq" + ("" if self.clones else ", Clone")
        out = f"#[derive({derives})]\n"
        if self.enum:
            types = ", ".join(kind for kind, _ in parts)
            values = ", ".join(value for _, value in parts)
            out += f"pub enum {me} {{\n    Empty\n    Full({types})\n}}\n\n"
            made = f"{me}::Full({values})"
            clone = f"{me}::Empty"
        else:
            out += f"pub struct {me} {{\n" + "".join(f"    f{i}: {kind}\n" for i, (kind, _) in enumerate(parts)) + "}\n\n"
            made = f"{me} {{ " + ", ".join(f"f{i}: {value}" for i, (_, value) in enumerate(parts)) + " }"
            clone = f"{me} {{ " + ", ".join(f"f{i}: self.f{i}.clone()" for i in range(len(parts))) + " }"
        out += f"pub fn make{self.at}() -> {me} {{\n    {made}\n}}\n\n"
        if self.clones:
            out += f'impl Clone for {me} {{\n    fn clone(&self) -> {me} {{\n        println("clone {self.at}")\n        {clone}\n    }}\n}}\n\n'
        trait = "Drop" if self.drops else "Quiet"
        out += f'impl {trait} for {me} {{\n    fn drop(&mut self) {{\n        println("drop {self.at}")\n    }}\n}}\n\n'
        return out

    def edit(self, rng):
        what = rng.choice(["hold"] * 5 + ["contain"] * 5 + ["order"] * 2 + ["drop"] * 5 + ["clone", "more", "less", "kind"])
        if what in ("hold", "contain"):
            at = rng.randrange(len(self.fields))
            container, inner = self.field(rng, chain=at == 0)
            if what == "contain":
                inner = self.fields[at][1]
            self.fields[at] = (container, inner)
        elif what == "drop":
            self.drops = not self.drops
        elif what == "order":
            self.fields.reverse()
        elif what == "clone":
            self.clones = not self.clones
        elif what == "more":
            self.fields.append(self.field(rng))
        elif what == "less" and len(self.fields) > 1:
            self.fields.pop()
        else:
            self.enum = not self.enum
        return f"T{self.at}: {what}"


def source(types):
    hub = "#[derive(Clone, Debug, PartialEq)]\npub struct Wrap<T> {\n    pub inner: T\n}\n\n"
    hub += "pub trait Quiet {\n    fn drop(&mut self)\n}\n\n"
    hub += f"pub struct Hub {{\n    pub first: Vec<T0>\n    pub middle: Vec<T{len(types) // 2}>\n}}\n"
    return "use std::sync::Arc\n\n" + "".join(kind.text() for kind in types) + hub


def put(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)


def run(shibac, package, release, verify=False):
    env = dict(os.environ, SHIBA_DAEMON="0", SHIBA_TIMINGS="1")
    env.pop("SHIBA_MONO_VERIFY", None)
    if verify:
        env["SHIBA_MONO_VERIFY"] = "1"
    done = subprocess.run([shibac, "run"] + ["--release"] * release, cwd=package, env=env, capture_output=True, text=True)
    return done.returncode, done.stdout, done.stderr


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("shibac")
    parser.add_argument("--seed", type=int, default=140)
    parser.add_argument("--edits", type=int, default=100)
    parser.add_argument("--types", type=int, default=6)
    parser.add_argument("--dependency", action="store_true", help="the types in a package of their own")
    parser.add_argument("--release", action="store_true", help="release builds, which need LLVM")
    parser.add_argument("--keep", action="store_true", help="keep the package")
    args = parser.parse_args()
    shibac = os.path.abspath(args.shibac)
    rng = random.Random(args.seed)
    root = tempfile.mkdtemp(prefix="shiba-types-")
    package = os.path.join(root, "edited", "app")
    manifest = '[package]\nname = "{}"\nversion = "0.1.0"\n'
    if args.dependency:
        place = os.path.join(root, "edited", "types", "src", "lib.shiba")
        put(os.path.join(root, "edited", "types", "shiba.toml"), manifest.format("types"))
        put(os.path.join(package, "shiba.toml"), manifest.format("app") + '\n[dependencies]\ntypes = { path = "../types" }\n')
        put(os.path.join(package, "src", "main.shiba"), MAIN.replace("mod types\n", ""))
    else:
        place = os.path.join(package, "src", "types.shiba")
        put(os.path.join(package, "shiba.toml"), manifest.format("app"))
        put(os.path.join(package, "src", "main.shiba"), MAIN)
    put(os.path.join(package, "src", "still.shiba"), STILL)
    types = [Type(at, args.types, rng) for at in range(args.types)]
    began = time.time()
    failed = False
    partial = 0
    edit = "the first build"
    for step in range(args.edits + 1):
        if step:
            edit = rng.choice(types).edit(rng)
        put(place, source(types))
        built = run(shibac, package, args.release, verify=step % 2 == 1)
        partial += "mono partial" in built[2]
        clean = os.path.join(root, "clean")
        shutil.rmtree(clean, ignore_errors=True)
        shutil.copytree(os.path.join(root, "edited"), clean, ignore=shutil.ignore_patterns("target"))
        whole = run(shibac, os.path.join(clean, "app"), args.release)
        if whole[0] != 0:
            print(f"seed {args.seed}, edit {step} ({edit}): the clean build fails; this script is wrong\n{whole[1]}{whole[2]}")
            failed = True
        elif built[:2] != whole[:2]:
            print(f"seed {args.seed}, edit {step} ({edit}): differs from a clean build")
            print(f"--- on the last build\n{built[1]}{built[2]}--- clean\n{whole[1]}")
            failed = True
        if failed:
            break
    else:
        print(f"seed {args.seed}: {args.edits} edits, {partial} partial, no difference, {time.time() - began:.0f} s")
        if partial * 5 < args.edits:
            print("too few partial builds: this tests nothing")
            failed = True
    if args.keep or failed:
        print(f"kept {root}")
    else:
        shutil.rmtree(root)
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
