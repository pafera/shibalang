#!/usr/bin/env python3
"""Seeded random edits to the types of a small program, each build against a clean one.

    python3 tests/incremental/random_types.py <shibac> [--seed S] [--programs P] [--edits N] [--dependency] [--opaque]
        [--release] [--keep]

The program is a line of types that hold one another, and a few random uses of them (USES), in
files that no edit touches. Each edit changes one type: what a field holds and in which container, a
field or variant more or less, a `Drop` or a hand-written `Clone` added or removed. Most edits
leave the number of definitions as it is, as one that does not is always collected whole: an
unused field holds a `()`, and a type without a `Drop` has a like impl of another trait. Then the
package is built on what the last build left, and a copy of it from nothing. Both must build,
and print the same: each `drop` prints a line, so one that is not run is found too. Every other
build runs under SHIBA_MONO_VERIFY=1, which compares what was collected.

Above a quarter of the instances to collect again the compiler collects them all, which hides
what a part would miss: so the program has many functions that no edit touches, and the test
fails if too few builds were partial.

A stored object is named by its key. So one that has the name of a clean build's object and other
bytes was reused though it should not have been. This check shares no key with the compiler, as
SHIBA_MONO_VERIFY does.

Exits 1 at the first difference, printing the seed, the edit and both outputs.
"""

import argparse
import os
import random
import re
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

# Helpers, each a module and so an object of its own. No edit touches them.
HELPERS = {
    "last": """pub fn last<I: Iterator>(items: I) -> Option<I::Item> {
    let mut last = None
    for item in items {
        last = Some(item)
    }
    last
}
""",
    "none": """pub fn none<I: Iterator>(_items: I) -> usize {
    let none: Vec<I::Item> = Vec::new()
    none.len()
}
""",
    "shown": """use std::fmt::Debug

pub fn shown<I: Iterator>(items: I) -> String where I::Item: Debug {
    let mut out = String::new()
    for item in items {
        out = format!("{item:?}")
    }
    out
}
""",
    "twice": """pub fn twice<T: Clone>(value: &T) -> (T, T) {
    (value.clone(), value.clone())
}
""",
    "same": """pub fn same<T: PartialEq>(left: &T, right: &T) -> bool {
    left == right
}
""",
    "show": """use std::fmt::Debug

pub trait Base {
    fn base(&self) -> usize
}

pub trait Show: Base {
    fn show(&self) -> String
}

impl<T: Debug> Base for T {
    fn base(&self) -> usize {
        std::mem::size_of::<T>()
    }
}

impl<T: Debug> Show for T {
    fn show(&self) -> String {
        format!("{self:?}")
    }
}

pub fn boxed<T: Debug + 'static>(value: T) -> Box<dyn Show> {
    Box::new(value)
}
""",
    # An edit that reaches one of these is always collected whole.
    "opaque": """use std::fmt::Debug
use types::*

pub trait Family {
    type Out: Debug
    fn give() -> Self::Out
}

impl Family for i64 {
    type Out = T1
    fn give() -> T1 {
        make1()
    }
}

impl Family for u8 {
    type Out = Vec<T4>
    fn give() -> Vec<T4> {
        vec![make4()]
    }
}

pub fn family<F: Family>() -> String {
    let given = vec![F::give()]
    format!("{given:?} {}", std::mem::size_of::<F::Out>())
}

pub fn maker() -> impl Fn(i64) -> T3 {
    |_| make3()
}

pub fn many() -> impl Iterator<Item = T0> {
    (0..2).map(|_| make0())
}
""",
}

# What the program does: each is a function in a module of its own, that no edit touches. Most
# know the types only through what a function, a closure or an iterator gives.
USES = [
    """    println("{}", last((0..3).map(|_| make0())).is_some())""",
    """    println("{}", last((0..3).map(step)).is_some())""",
    """    println("{}", shown((0..2).map(step)))""",
    """    println("{}", shown((0..2).map(|_| make1()).filter(|one| one == one).map(|one| (one, 1))))""",
    """    println("{}", (0..3).map(|_| make5()).filter(|one| one == one).count())""",
    """    println("{}", last((0..2).map(|_| make1()).zip((0..2).map(|_| make5())).skip(1)).is_some())""",
    """    println("{}", shown((0..2).map(|_| || make4()).map(|make| make())))""",
    """    println("{}", none((0..2).map(|_| make3())))""",
    """    println("{}", none((0..2).map(|_| vec![make2()])))""",
    """    let boxed: Box<dyn Fn() -> T2> = Box::new(|| make2())
    println("{:?}", boxed())""",
    """    let pointer: fn(i64) -> T2 = step
    println("{}", last((0..2).map(pointer)).is_some())""",
    """    println("{:?} {}", last((0..2).map(|_| [7u8; SIZE])).map(|it| it.len()), LIMIT)""",
    """    let mut slot = (0..2).map(|_| make4()).peekable()
    println("{}", slot.peek().is_some())
    println("{}", last(slot).is_some())""",
    """    let row: Vec<_> = (0..2).map(|_| make3()).collect()
    let sizes: Vec<usize> = row.iter().map(|one| std::mem::size_of_val(one)).collect()
    println("{sizes:?}")""",
    """    let made = (0..2).fold(None, |_, _| Some(make2()))
    println("{:?}", made.map(|it| (it, 2)))""",
    """    let value = make0()
    let (left, right) = twice(&value)
    drop(left)
    println("left")
    let held = fn() -> bool { same(&right, &value) }
    println("{}", held())""",
    """    let object = boxed(make0())
    println("{}", object.show())
    let base: Box<dyn Base> = object
    println("{}", base.base())""",
    """    let shared = Rc::new(make0())
    let many = vec![shared.clone(), shared]
    println("{}", many.len())""",
    """    println("{} {}", std::mem::needs_drop::<T0>(), std::mem::size_of::<Option<T1>>())""",
    """    println("{}", NONE.is_none())""",
    """    println("{}", HELD.lock().unwrap().replace(make1()).is_none())
    drop(HELD.lock().unwrap().take())""",
    """    let none: Vec<Hub> = Vec::new()
    println("{}", none.len())""",
]
OPAQUE = [
    """    println("{} {}", family::<i64>(), family::<u8>())""",
    """    println("{}", shown((0..2).map(maker())))""",
    """    println("{}", last(many().filter(|one| one == one)).is_some())""",
]


def program(rng, dependency, opaque):
    """The modules no edit touches, with a few of the uses: an object holds a whole module, so in
    a program with many of them some other instance makes it anew."""
    uses = rng.sample(USES, rng.randrange(1, 5)) + (rng.sample(OPAQUE, 1) if opaque else [])
    files = {"still": STILL}
    calls = ""
    for at, use in enumerate(uses):
        text = "use std::rc::Rc\nuse std::sync::Mutex\nuse types::*\n"
        for module, helper in HELPERS.items():
            names = re.findall(r"^pub (?:fn|trait) (\w+)", helper, re.M)
            if any(re.search(rf"\b{name}\b", use) for name in names):
                files[module] = helper
                text += f"use {module}::*\n"
        if "step" in use:
            text += "\nfn step(_: i64) -> T2 {\n    make2()\n}\n"
        if "NONE" in use:
            text += "\nconst NONE: Option<T0> = None\n"
        if "HELD" in use:
            text += "\nstatic HELD: Mutex<Option<T1>> = Mutex::new(None)\n"
        files[f"use{at}"] = f"{text}\npub fn go() {{\n{use}\n}}\n"
        calls += f"    use{at}::go()\n    println(\"--\")\n"
    modules = sorted(files) + ([] if dependency else ["types"])
    mods = "".join(f"mod {name}\n" for name in modules)
    files["main"] = f'{mods}\nfn main() {{\n{calls}    println("{{}}", still::all())\n}}\n'
    return files


STILL = "".join(f"fn still{i}() -> i64 {{\n    {i}\n}}\n\n" for i in range(500))
STILL += "pub fn all() -> i64 {\n    let mut sum = 0\n" + "".join(f"    sum += still{i}()\n" for i in range(500)) + "    sum\n}\n"


class Type:
    def __init__(self, at, count, rng):
        self.at = at
        self.count = count
        self.enum = rng.random() < 0.3
        self.drops = rng.random() < 0.3
        self.clones = False
        self.repr = ""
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
        out = f"#[derive({derives})]\n" + ("" if self.enum else self.repr)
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
        what = rng.choice(["hold"] * 5 + ["contain"] * 5 + ["order"] * 2 + ["drop"] * 5 + ["clone", "more", "less", "kind", "repr", "repr"])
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
        elif what == "repr":
            self.repr = rng.choice(["", "#[repr(C)]\n"])
        elif what == "clone":
            self.clones = not self.clones
        elif what == "more":
            self.fields.append(self.field(rng))
        elif what == "less" and len(self.fields) > 1:
            self.fields.pop()
        else:
            self.enum = not self.enum
        return f"T{self.at}: {what}"


def source(types, size):
    hub = "#[derive(Clone, Debug, PartialEq)]\npub struct Wrap<T> {\n    pub inner: T\n}\n\n"
    hub += f"pub const SIZE: usize = {size}\n\npub const LIMIT: i64 = {size} * 3\n\n"
    hub += "pub trait Quiet {\n    fn drop(&mut self)\n}\n\n"
    hub += f"pub struct Hub {{\n    pub first: Vec<T0>\n    pub middle: Vec<T{len(types) // 2}>\n}}\n"
    return "use std::sync::Arc\n\n" + "".join(kind.text() for kind in types) + hub


def put(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)


def objects(target):
    found = {}
    for folder, _, files in os.walk(target):
        for name in files:
            if name.endswith(".o"):
                with open(os.path.join(folder, name), "rb") as f:
                    found[name] = f.read()
    return found


def compare(kept, target):
    """The objects both have by name but not by content, and how many both have."""
    kept, clean = objects(kept), objects(target)
    both = [name for name in clean if name in kept]
    return [name for name in both if kept[name] != clean[name]], len(both)


def run(shibac, package, release, verify=False):
    env = dict(os.environ, SHIBA_DAEMON="0", SHIBA_TIMINGS="1", SHIBA_SHARED_CACHE="")
    env.pop("SHIBA_MONO_VERIFY", None)
    if verify:
        env["SHIBA_MONO_VERIFY"] = "1"
    done = subprocess.run([shibac, "run"] + ["--release"] * release, cwd=package, env=env, capture_output=True, text=True)
    return done.returncode, done.stdout, done.stderr


def series(args, seed):
    """Edit one program `args.edits` times: whether all went well, and how many builds were partial."""
    shibac = os.path.abspath(args.shibac)
    rng = random.Random(seed)
    root = tempfile.mkdtemp(prefix="shiba-types-")
    package = os.path.join(root, "edited", "app")
    manifest = '[package]\nname = "{}"\nversion = "0.1.0"\n'
    if args.dependency:
        place = os.path.join(root, "edited", "types", "src", "lib.shiba")
        put(os.path.join(root, "edited", "types", "shiba.toml"), manifest.format("types"))
        put(os.path.join(package, "shiba.toml"), manifest.format("app") + '\n[dependencies]\ntypes = { path = "../types" }\n')
    else:
        place = os.path.join(package, "src", "types.shiba")
        put(os.path.join(package, "shiba.toml"), manifest.format("app"))
    for name, text in program(rng, args.dependency, args.opaque).items():
        put(os.path.join(package, "src", f"{name}.shiba"), text)
    target = os.path.join(package, "target")
    kept = os.path.join(root, "kept")
    size = 3
    types = [Type(at, args.types, rng) for at in range(args.types)]
    began = time.time()
    failed = False
    partial = 0
    compared = 0
    edit = "the first build"
    for step in range(args.edits + 1):
        if step:
            if rng.random() < 0.05:
                size, edit = rng.choice([1, 4, 9, 40]), "SIZE"
            else:
                edit = rng.choice(types).edit(rng)
        put(place, source(types, size))
        built = run(shibac, package, args.release, verify=step % 2 == 1)
        partial += "mono partial" in built[2]
        # In the same place, as an object may name its folder.
        os.rename(target, kept)
        whole = run(shibac, package, args.release)
        wrong, same = compare(kept, target)
        shutil.rmtree(target)
        os.rename(kept, target)
        if whole[0] != 0:
            print(f"seed {seed}, edit {step} ({edit}): the clean build fails; this script is wrong\n{whole[1]}{whole[2]}")
            failed = True
        elif built[:2] != whole[:2]:
            print(f"seed {seed}, edit {step} ({edit}): differs from a clean build")
            print(f"--- on the last build\n{built[1]}{built[2]}--- clean\n{whole[1]}")
            failed = True
        elif wrong:
            print(f"seed {seed}, edit {step} ({edit}): the last build's objects differ from a clean build's: {wrong}")
            failed = True
        if failed:
            break
        compared += same
    else:
        print(f"seed {seed}: {args.edits} edits, {partial} partial, {compared} objects compared, no difference, {time.time() - began:.0f} s")
    if args.keep or failed:
        print(f"kept {root}")
    else:
        shutil.rmtree(root)
    return not failed, partial


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("shibac")
    parser.add_argument("--seed", type=int, default=140)
    parser.add_argument("--programs", type=int, default=1, help="one each from this seed on")
    parser.add_argument("--edits", type=int, default=10)
    parser.add_argument("--types", type=int, default=6)
    parser.add_argument("--dependency", action="store_true", help="the types in a package of their own")
    parser.add_argument("--opaque", action="store_true", help="associated types and `impl Trait` too")
    parser.add_argument("--release", action="store_true", help="release builds, which need LLVM")
    parser.add_argument("--keep", action="store_true", help="keep the package")
    args = parser.parse_args()
    partial = 0
    for seed in range(args.seed, args.seed + args.programs):
        well, some = series(args, seed)
        partial += some
        if not well:
            sys.exit(1)
    if partial * 5 < args.programs * args.edits and not args.opaque:
        sys.exit("too few partial builds: this tests nothing")


if __name__ == "__main__":
    main()
