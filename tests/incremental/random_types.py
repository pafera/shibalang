#!/usr/bin/env python3
"""Seeded random edits to the types of a small program, each build against a clean one.

    python3 tests/incremental/random_types.py <shibac> [--seed S] [--programs P] [--edits N] [--dependency] [--opaque]
        [--release] [--keep]

The program is a line of types that hold one another, and one or two uses of them, in files that
no edit touches. Each seed is for one kind of use, in turn (USES, OPAQUE, SWAPS), so as many
`--programs` as there are kinds have each once. Each edit changes one type, mostly one that the
uses name: what a field holds and in which container, a field or variant more or less, a `Drop`
or a hand-written `Clone` added or removed. Some change a length, or which type a function, an
associated type or an `impl Trait` stands for, or swap what two items have. Most edits leave the number of definitions as it
is, as one that does not is always collected whole: an unused field holds a `()`, and a type
without a `Drop` has a like impl of another trait. Then the package is built twice, on the last
build's target and from nothing in the same place, and both must print the same.

Above a quarter of the instances to collect again the compiler collects them all, which hides
what a part would miss: so the program has many functions that no edit touches, and the test
fails if too few builds were partial.

A stored object is named by its key. So one that has the name of a clean build's object and other
bytes was reused though it should not have been. The program made from them is compared too.
This check shares no key with the compiler, as SHIBA_MONO_VERIFY does.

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
    "table": """use types::*

pub trait Table {
    type Key
    fn key(&self) -> Self::Key
}

pub trait Whole: Table {
    fn whole(&self) -> usize {
        std::mem::size_of_val(&self.key())
    }
}

pub trait Kept<A> {
    type Got
    fn keep(&self, one: A) -> Self::Got
}

pub struct Desk

impl Table for Desk {
    type Key = T3
    fn key(&self) -> T3 {
        make3()
    }
}

impl Whole for Desk {}

impl Kept<T2> for Desk {
    type Got = T1
    fn keep(&self, _one: T2) -> T1 {
        make1()
    }
}
""",
    "asked": """use table::Table

pub fn asked<K>(one: &dyn Table<Key = K>) -> usize {
    let key = one.key()
    std::mem::size_of_val(&key)
}
""",
    "shell": """use types::T2

pub struct Shell(T2)
""",
    "twin": """use types::{T1, T4}

pub struct Twin(pub T1, T4)
""",
    "case": """use types::Core

#[derive(Debug, Clone, Serialize)]
pub struct Case {
    pub core: Core
}
""",
    "again": """use types::Core

pub fn again(core: &Core) -> i64 {
    core.clone().n
}
""",
    "both": """use types::Worthy

pub fn both<W: Worthy>() -> i64 {
    W::GOOD * 10 + W::BAD
}
""",
    # An edit that reaches one of these is always collected whole. Each is alone in its module,
    # as one that reaches `foreign` also builds every object again.
    "family": """use std::fmt::Debug
use types::*

pub trait Family {
    type Out: Debug
    fn give() -> Self::Out
}

pub struct Near

impl Family for Near {
    type Out = T1
    fn give() -> T1 {
        make1()
    }
}

pub struct Far

impl Family for Far {
    type Out = Vec<T4>
    fn give() -> Vec<T4> {
        vec![make4()]
    }
}

pub fn family<F: Family>() -> String {
    let given = vec![F::give()]
    format!("{given:?} {}", std::mem::size_of::<F::Out>())
}
""",
    "foreign": """use std::fmt::Debug
use types::*

pub trait Foreign {
    type Out: Debug
    fn away() -> Self::Out
}

impl Foreign for i64 {
    type Out = T1
    fn away() -> T1 {
        make1()
    }
}

pub fn foreign<F: Foreign>() -> String {
    let given = vec![F::away()]
    format!("{given:?} {}", std::mem::size_of::<F::Out>())
}
""",
    "maker": """use std::fmt::Debug
use types::*

pub fn maker() -> impl Fn(i64) -> T3 {
    |_| make3()
}
""",
    "many": """use std::fmt::Debug
use types::*

pub fn many() -> impl Iterator<Item = T0> {
    (0..2).map(|_| make0())
}
""",
    "veil": """use std::fmt::Debug
use types::*

#[derive(Debug, Clone)]
struct Hidden {
    held: T2
    after: i64
}

pub fn veil(after: i64) -> impl Debug {
    Hidden { held: make2(), after: after }
}

pub fn veiled() -> impl Debug {
    (veil(1), veil(2))
}

pub fn twofold() -> impl Debug {
    vec![Some(veiled())]
}
""",
    "hand": """use std::fmt::Debug
use types::*

pub struct Hand(pub i64)

pub trait Handing {
    fn hand(&self) -> impl Debug
}

impl Handing for Hand {
    fn hand(&self) -> impl Debug {
        (make5(), self.0)
    }
}

pub fn handed<H: Handing>(hand: &H) -> String {
    let given = [hand.hand(), hand.hand()]
    format!("{given:?}")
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
    # A function in a function, in a method and in a closure.
    """    fn inner(_: i64) -> T3 {
        make3()
    }
    println("{}", last((0..3).map(inner)).is_some())""",
    """    fn outer() -> usize {
        fn inner(_: i64) -> T1 {
            make1()
        }
        none((0..3).map(inner)) + (0..2).map(inner).count()
    }
    println("{}", outer())""",
    ("""struct Maker

impl Maker {
    fn one(_: i64) -> T4 {
        make4()
    }

    fn all(&self) -> String {
        fn inner(_: i64) -> T0 {
            make0()
        }
        shown((0..2).map(inner))
    }
}
""", """    println("{}", last((0..3).map(Maker::one)).is_some())
    println("{}", Maker.all())"""),
    """    let count = |n: i64| {
        fn inner(_: i64) -> T2 {
            make2()
        }
        none((0..n).map(inner))
    }
    println("{}", count(2))""",
    # Types and impls in a function.
    """    #[derive(Debug, Clone, PartialEq)]
    struct Local {
        held: T1
        after: i64
    }
    println("{}", shown((0..2).map(|at| Local { held: make1(), after: at })))""",
    """    enum Local {
        Some(T5, i64)
        None
    }
    let row = (0..2).map(|at| if at == 0 { Local::None } else { Local::Some(make5(), at) })
    println("{}", match last(row) {
        Some(Local::Some(_, at)) => at,
        _ => 9,
    })""",
    # By a path, through a renaming `use`, an alias, and what is picked by its type.
    """    println("{}", last((0..3).map(types::give)).is_some())""",
    ("""use types::give as handed
""", """    println("{}", shown((0..2).map(handed)))"""),
    """    println("{}", last((0..3).map(|_| alias())).is_some())""",
    """    println("{}", last((0..3).map(|at| T5::from(at))).is_some())""",
    """    let row: Vec<T5> = (0..3).map(Into::into).collect()
    println("{}", last(row.into_iter()).is_some())""",
    """    println("{:?}", last((0..3).map(|_| Given::given())).map(|one: T3| one))""",
    """    let all: Vec<_> = (0..3).map(|_| make2()).map(Some).collect()
    println("{}", last(all.into_iter()).is_some())""",
    """    println("{}", last((0..3).map(Wrap::of)).is_some())""",
    # What an operator, `?`, a loop, a pattern or a deref gives.
    """    println("{}", last((0..3).map(|at| Op(at) + 1)).is_some())""",
    """    fn tried(n: i64) -> Result<i64, T4> {
        let one = failing(n)?
        Ok(one + 1)
    }
    println("{:?}", last((0..3).map(tried)).map(|it| it.is_err()))""",
    """    let mut seen = 0
    for (at, one) in (Row { left: 3 }).enumerate() {
        seen += at + std::mem::size_of_val(&one)
    }
    println("{seen}")""",
    """    println("{}", last(Row { left: 3 }).is_some())""",
    """    println("{}", last((0..2).map(|_| std::mem::size_of_val(&*Holder { held: make1() }))).unwrap())""",
    # Std's containers and threads.
    """    let mut map = std::collections::HashMap::new()
    map.entry(1).or_insert_with(make3)
    println("{:?}", map.get(&1).is_some())""",
    """    let joined = std::thread::spawn(|| std::mem::size_of_val(&make5())).join()
    println("{}", joined.unwrap())""",
    """    let cell = std::cell::RefCell::new(None)
    cell.replace(Some(make2()))
    println("{}", cell.borrow().is_some())""",
    """    let mut row: Vec<_> = (0..4).map(|at| (at, make1())).collect()
    row.sort_by_key(|one| -one.0)
    println("{:?}", row.chunks(3).map(|part| part.len()).collect::<Vec<_>>())""",
    """    let nested = |n: i64| move |m: i64| (n + m, make4())
    println("{:?}", last((0..2).map(nested(1))).map(|it| it.0))""",
    """    println("{:?}", last((0..2).scan(1, |sum, at| { *sum += at; Some((*sum, make0())) })).map(|it| it.0))""",
    """    println("{}", (0..2).flat_map(|_| vec![make1(), make1()]).skip(1).count())""",
    # A `dyn` with associated types: bound, through a supertrait, and of a generic trait.
    """    let one: Box<dyn Table<Key = T3>> = Box::new(Desk)
    println("{}", asked(&*one))""",
    """    let one: &dyn Table<Key = T3> = &Desk
    println("{}", last((0..2).map(|_| one.key())).is_some())""",
    """    let one: Box<dyn Whole<Key = T3>> = Box::new(Desk)
    println("{} {}", last((0..2).map(|_| one.key())).is_some(), one.whole())""",
    """    let one: Box<dyn Kept<T2, Got = T1>> = Box::new(Desk)
    println("{}", last((0..2).map(|_| one.keep(make2()))).is_some())""",
    """    let mut one: Box<dyn Iterator<Item = T2>> = Box::new((0..3).map(|_| make2()))
    println("{} {}", one.next().is_some(), last(one).is_some())""",
    """    let mut one: Box<dyn DoubleEndedIterator<Item = T4>> = Box::new(vec![make4(), make4()].into_iter())
    println("{} {}", one.next_back().is_some(), one.next().is_some())""",
    """    let one: Box<dyn Fn(T1) -> T5> = Box::new(|_| make5())
    println("{}", last((0..2).map(|_| one(make1()))).is_some())""",
    # Constants, statics and sizes.
    ("""static MAKE: fn(i64) -> T2 = give2

fn give2(_: i64) -> T2 {
    make2()
}
""", """    println("{}", last((0..2).map(MAKE)).is_some())"""),
    ("""static LAZY: std::sync::LazyLock<Vec<T3>> = std::sync::LazyLock::new(|| vec![make3(), make3()])
""", """    println("{:?}", LAZY.last())"""),
    ("""const WIDE: usize = std::mem::size_of::<[i64; SIZE]>()
""", """    println("{} {}", WIDE, std::mem::align_of::<T2>())"""),
    """    let row = [1u8; types::SIZE + 1]
    println("{} {}", row.len(), std::mem::size_of_val(&row))""",
    """    println("{} {}", Sized::<T4>::WIDTH, types::Hub::LEVEL)""",
    """    let row: types::Row8 = [0; types::SIZE]
    println("{}", last((0..2).map(|_| row)).map_or(0, |it| it.len()))""",
    """    println("{}", last((0..2).map(|_| types::Grid::new())).map_or(0, |it| it.width()))""",
]
OPAQUE = [
    """    println("{} {}", family::<Near>(), family::<Far>())""",
    """    println("{}", foreign::<i64>())""",
    """    println("{}", shown((0..2).map(maker())))""",
    """    println("{}", last(many().filter(|one| one == one)).is_some())""",
    """    println("{:?}", last((0..3).map(|_| veiled())))""",
    """    println("{:?}", last((0..3).map(veil)))""",
    """    println("{:?}", last((0..3).map(|_| twofold())))""",
    """    let hand = Hand(1)
    println("{}", shown((0..3).map(|_| hand.hand())))""",
    """    println("{}", handed(&Hand(1)))""",
    """    println("{:?}", last((0..3).map(|_| types::secret())))""",
    """    println("{:?}", last((0..3).map(|_| types::changing())).is_some())""",
    """    println("{}", shown(types::secrets()))""",
]

# What two items have swaps, a method comes and goes beside a trait's of that name, and a field
# without a name holds the edited type.
SWAPS = [
    """    println("{} {}", Left::WORTH, Right::WORTH)""",
    """    println("{} {}", PORT, STARBOARD)""",
    """    println("{} {}", std::mem::size_of::<Long>(), std::mem::size_of::<Short>())""",
    """    println("{} {}", ebb(), flow())""",
    """    println("{} {}", std::mem::size_of::<Ebb>(), std::mem::size_of::<Flow>())""",
    """    println("{} {}", Left { n: 1 }.worth(), Right { n: 1 }.worth())""",
    """    println("{} {}", Left { n: 1 }.first(), Left { n: 1 }.second())""",
    """    println("{} {}", both::<Left>(), both::<Right>())""",
    """    println("{}", std::mem::size_of::<Shell>())""",
    """    println("{}", last((0..2).map(|_| Vec::<Shell>::with_capacity(2))).is_some())""",
    """    println("{}", std::mem::size_of::<(Twin, u8)>())""",
    """    println("{:?}", Case { core: Core { n: 1 } }.clone())""",
    """    println("{}", std::json::to_string(&Case { core: Core { n: 1 } }))""",
    """    println("{}", again(&Core { n: 1 }))""",
    # What the compiler calls and the text does not name.
    ("""use std::json::*
""", """    println("{}", json!({"core": Core { n: 1 }}).to_string())"""),
    """    println("[{:0SPAN$}]", 7)""",
    """    for at in (Tide { left: 2 }) {
        println("{at}")
    }""",
    """    let mut text = String::new()
    write!(text, "{} {}", Formed { n: 1 }.n, 2).unwrap()
    println("{text}")""",
]


def chosen(rng, seed, opaque):
    """The kind of use this seed is for, each in turn, and in every other program one more: in an
    object with many uses some other instance makes it anew."""
    kinds = OPAQUE if opaque else USES + OPAQUE + SWAPS
    return [kinds[seed % len(kinds)]] + rng.sample(USES, rng.randrange(2))


def program(uses, dependency):
    """The modules no edit touches, with `uses`."""
    files = {"still": STILL}
    calls = ""
    for at, use in enumerate(uses):
        items, use = use if isinstance(use, tuple) else ("", use)
        text = "use std::rc::Rc\nuse std::sync::Mutex\nuse types::*\n"
        for module, helper in HELPERS.items():
            names = re.findall(r"^pub (?:fn|trait|struct) (\w+)", helper, re.M)
            if any(re.search(rf"\b{name}\b", use) for name in names) or any(
                re.search(rf"\b{name}\b", items) for name in names
            ):
                files[module] = helper
                text += f"use {module}::*\n"
        text += items if items.startswith("use ") else "\n" + items if items else ""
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


def source(types, size, picked, uses, turned=False):
    """The types and what `uses` needs beside them. `picked` is a type that some names stand for:
    it changes, and they do not. `turned` swaps what the items for SWAPS have."""
    one, two = (4, 3) if turned else (3, 4)
    ahead, astern = ("starry", "lunar") if turned else ("lunar", "starry")
    own = "" if turned else "x"
    make = f"make{picked}()"
    hub = "#[derive(Clone, Debug, PartialEq)]\npub struct Wrap<T> {\n    pub inner: T\n}\n\n"
    hub += f"pub const SIZE: usize = {size}\n\npub const LIMIT: i64 = {size} * 3\n\n"
    hub += "pub trait Quiet {\n    fn drop(&mut self)\n}\n\n"
    # Only what the uses name: the compiler's keys go by names, and with an `Item` or a `next` here
    # every helper would be built anew at each edit, right or not.
    extras = {
        r"Left": """pub struct Left {
    pub n: i64
}

pub struct Right {
    pub n: i64
}

""",
        # One item each, alike but for the value: the two swap all that they have.
        r"WORTH": f"""impl Left {{
    pub const WORTH: i64 = {one}
}}

impl Right {{
    pub const WORTH: i64 = {two}
}}

""",
        r"worth": f"""impl Left {{
    pub fn worth(&self) -> i64 {{
        {one}
    }}
}}

impl Right {{
    pub fn worth(&self) -> i64 {{
        {two}
    }}
}}

""",
        r"first": f"""pub trait Ranked {{
    fn first(&self) -> i64
    fn second(&self) -> i64
}}

impl Ranked for Left {{
    fn first(&self) -> i64 {{
        {one}
    }}
    fn second(&self) -> i64 {{
        {two}
    }}
}}

""",
        r"both": f"""pub trait Worthy {{
    const GOOD: i64
    const BAD: i64
}}

impl Worthy for Left {{
    const GOOD: i64 = {one}
    const BAD: i64 = {two}
}}

impl Worthy for Right {{
    const GOOD: i64 = {two}
    const BAD: i64 = {one}
}}

""",
        r"PORT": f"""pub static PORT: i64 = {one}

pub static STARBOARD: i64 = {two}

""",
        r"Long": f"""pub struct Long {{
    pub cells: [u8; {one}]
}}

pub struct Short {{
    pub cells: [u8; {two}]
}}

""",
        r"ebb|Ebb": f"""pub use {ahead}::mark as ebb
pub use {astern}::mark as flow
pub use {ahead}::Mark as Ebb
pub use {astern}::Mark as Flow

""",
        r"Core|Case": f"""#[derive(Debug)]
pub struct Core {{
    pub n: i64
}}

impl Core {{
    pub fn clone{own}(&self) -> Core {{
        Core {{ n: 99 }}
    }}

    pub fn to_json{own}(&self) -> std::json::Value {{
        std::json::Value::Null
    }}
}}

impl Clone for Core {{
    fn clone(&self) -> Core {{
        Core {{ n: self.n }}
    }}
}}

impl std::json::Serialize for Core {{
    fn to_json(&self) -> std::json::Value {{
        std::json::Value::from(self.n)
    }}
}}

""",
        r"0SPAN": f"""pub const SPAN: usize = {one}

""",
        r"Tide": f"""pub struct Tide {{
    pub left: i64
}}

impl Iterator for Tide {{
    type Item = i64
    fn next(&mut self) -> Option<i64> {{
        self.left -= 1
        if self.left < 0 {{ None }} else {{ Some(1) }}
    }}
}}

impl Tide {{
    pub fn next{own}(&mut self) -> Option<i64> {{
        self.left -= 1
        if self.left < 0 {{ None }} else {{ Some(2) }}
    }}
}}

""",
        r"Formed": f"""pub struct Formed {{
    pub n: i64
}}

pub fn format{own}(_: &str, _: i64, _: i64) -> String {{
    "ours".to_string()
}}

""",
        r"give": f"""pub fn give(_: i64) -> T{picked} {{
    {make}
}}

""",
        r"alias": f"""pub type Alias = T{picked}

pub fn alias() -> Alias {{
    {make}
}}

""",
        r"secret": f"""pub fn secret() -> impl Debug + Clone {{
    {make}
}}

""",
        r"changing": f"""pub fn changing() -> impl Debug + Clone {{
    {["1i64", "1u8", make, "(2u16, 3i64)"][picked % 4]}
}}

""",
        r"secrets": f"""pub fn secrets() -> impl Iterator<Item = (i64, T{picked})> {{
    (0..2).map(|at| (at, {make}))
}}

""",
        r"Given": f"""pub trait Given {{
    fn given() -> Self
}}

impl Given for T3 {{
    fn given() -> T3 {{
        make3()
    }}
}}

""",
        r"Op": f"""pub struct Op(pub i64)

impl std::ops::Add<i64> for Op {{
    type Output = T{picked}
    fn add(self, _: i64) -> T{picked} {{
        {make}
    }}
}}

""",
        r"failing": f"""pub fn failing(n: i64) -> Result<i64, T4> {{
    if n == 1 {{
        Ok(n)
    }} else {{
        Err(make4())
    }}
}}

""",
        r"Row": f"""pub struct Row {{
    pub left: i64
}}

impl Iterator for Row {{
    type Item = T{picked}
    fn next(&mut self) -> Option<T{picked}> {{
        self.left -= 1
        if self.left < 0 {{ None }} else {{ Some({make}) }}
    }}
}}

""",
        r"Holder": f"""pub struct Holder {{
    pub held: T1
}}

impl std::ops::Deref for Holder {{
    type Target = T1
    fn deref(&self) -> &T1 {{
        &self.held
    }}
}}

""",
        r"Wrap::of": f"""impl<T> Wrap<T> {{
    pub fn of(inner: T) -> Wrap<(T, T{picked})> {{
        Wrap {{ inner: (inner, {make}) }}
    }}
}}

""",
        r"Sized": f"""pub struct Sized<T> {{
    pub one: T
}}

impl<T> Sized<T> {{
    pub const WIDTH: usize = {size} * 2
}}

""",
        r"LEVEL": f"""impl Hub {{
    pub const LEVEL: usize = {size} + 1
}}

""",
        r"Row8": f"""pub type Row8 = [u8; SIZE]

""",
        r"Grid": f"""pub type Grid = Table<i64, SIZE>

pub struct Table<T, const N: usize> {{
    pub cells: [Option<T>; N]
}}

impl<T, const N: usize> Table<T, N> {{
    pub fn new() -> Table<T, N> {{
        Table {{ cells: std::array::from_fn(|_| None) }}
    }}

    pub fn width(&self) -> usize {{
        N + std::mem::size_of::<T>()
    }}
}}

""",
        r"T5::from|Into::into": f"""impl From<i64> for T5 {{
    fn from(_: i64) -> T5 {{
        make5()
    }}
}}

""",
    }
    hub += "".join(text for name, text in extras.items() if re.search(rf"\b(?:{name})\b", uses))
    hub += f"pub struct Hub {{\n    pub first: Vec<T0>\n    pub middle: Vec<T{len(types) // 2}>\n}}\n"
    return "use std::fmt::Debug\nuse std::sync::Arc\n\n" + "".join(kind.text() for kind in types) + hub


def put(path, text):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w") as f:
        f.write(text)


def objects(target):
    found = {}
    for folder, _, files in os.walk(target):
        for name in files:
            if name.endswith(".o") or name == "app":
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
    uses = chosen(rng, seed, args.opaque)
    files = program(uses, args.dependency)
    # Most edits go to the types these name, or to the one that `types` has more names for.
    used = {int(at) for at in re.findall(r"\b(?:T|make)([0-5])\b", str(uses))}
    if any(kind in OPAQUE + SWAPS for kind in uses):
        hidden = "".join(text for name, text in files.items() if name in HELPERS)
        used |= {int(at) for at in re.findall(r"\b(?:make|T)([0-5])\b", hidden)}
    turns = any(kind in SWAPS for kind in uses)
    turned = False
    if any(f"size_of::<{name}>" in str(uses) or f"{name}()" in str(uses) for name in ("Ebb", "ebb")):
        # What the types' module gives other names, beside it.
        marks = {"lunar": ("i64", 1), "starry": ("u8", 2)}
        beside = "".join(f"mod {name}\n" for name in marks)
        for name, (kind, mark) in marks.items():
            text = f"pub struct Mark {{\n    pub one: {kind}\n}}\n\npub fn mark() -> i64 {{\n    {mark}\n}}\n"
            put(os.path.join(os.path.dirname(place), f"{name}.shiba"), text)
        if not args.dependency:
            files["main"] = beside + files["main"]
            beside = ""
    else:
        beside = ""
    for name, text in files.items():
        put(os.path.join(package, "src", f"{name}.shiba"), text)
    target = os.path.join(package, "target")
    kept = os.path.join(root, "kept")
    size, picked = 3, 0
    types = [Type(at, args.types, rng) for at in range(args.types)]
    began = time.time()
    failed = False
    partial = 0
    compared = 0
    edit = "the first build"
    for step in range(args.edits + 1):
        if step:
            what = rng.random()
            if what < 0.1:
                size, edit = rng.choice([1, 4, 9, 40]), "SIZE"
            elif what < 0.25:
                picked, edit = rng.randrange(args.types), "picked"
            else:
                edit = types[rng.choice(sorted(used) or [picked]) if rng.random() < 0.7 else rng.randrange(args.types)].edit(rng)
            if turns and rng.random() < 0.6:
                turned, edit = not turned, f"{edit}, turned"
        put(place, beside + source(types, size, picked, str(uses), turned))
        built = run(shibac, package, args.release, verify=step % 2 == 1)
        partial += "mono partial" in built[2]
        # In the same place, as an object may name its folder.
        os.rename(target, kept)
        whole = run(shibac, package, args.release, verify=step % 2 == 0)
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
        elif not same:
            print(f"seed {seed}, edit {step} ({edit}): no object to compare; this tests nothing")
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
    parser.add_argument("--opaque", action="store_true", help="only the uses of OPAQUE, mostly collected whole")
    parser.add_argument("--release", action="store_true", help="release builds, which need LLVM")
    parser.add_argument("--keep", action="store_true", help="keep the package")
    args = parser.parse_args()
    partial = 0
    for seed in range(args.seed, args.seed + args.programs):
        well, some = series(args, seed)
        partial += some
        if not well:
            sys.exit(1)
    if args.programs > 2 and partial * 5 < args.programs * args.edits and not args.opaque:
        sys.exit("too few partial builds: this tests nothing")


if __name__ == "__main__":
    main()
