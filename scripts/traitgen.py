#!/usr/bin/env python3
"""Random programs about traits, compared with rustc.

Each program has a few traits (associated types with bounds, a default such as
`Rhs = Self`, generic traits, methods that return `impl Trait`, lifetimes),
impls of them, generic functions with bounds, and calls. About two thirds of
the programs have one slip: a bound, an impl, a type or a lifetime that may not
fit. rustc says which programs are valid. What both accept is run, and the
output compared.

  python3 scripts/traitgen.py --shibac target/release/shibac [--seeds 0-199]
      [--seconds 60] [--jobs 4] [--work DIR] [--no-shrink]
      [--only FAMILY] [--show]

A seed gives the same program everywhere. Where both refuse one with a slip, the
program without it is compared too: a fault there would hide what the slip does.

Prints each difference with the smallest program that still has it, those that
shibac accepts and rustc refuses first; exits 1 on any. `KNOWN` has the
differences that are meant, and the faults that are not corrected yet.
"""
import argparse
import concurrent.futures
import os
import random
import re
import shutil
import subprocess
import sys
import tempfile
import time

# (what rustc says, what shibac says in each of its errors, text the program has,
# why). A pattern for each; the empty one fits all.
KNOWN = [
    ("^ok", "explicit lifetime required in the type of|the lifetime of `[xy]` must outlive", r"[xy]: \S*<u8 as Of<", "a fault: a parameter `<T as Tr<'x>>::Name` loses `'x` in the body"),
]

STD = ["Clone", "Copy", "Debug", "PartialEq", "Default", "PartialOrd"]
BASE = {
    "i32": set(STD),
    "bool": set(STD),
    "String": set(STD) - {"Copy"},
    "Vec<i32>": set(STD) - {"Copy"},
    "&'static str": set(STD),
}
VALUES = {
    "i32": ["3i32", "-7i32", "40i32"],
    "bool": ["true", "false"],
    "String": ['String::from("s")', 'String::from("long")'],
    "Vec<i32>": ["vec![1, 2]", "vec![5]"],
    "&'static str": ['"lit"', '"x"'],
}
# A use of a value `x` that needs a bound; each is a `String`.
USES = {
    "Clone": "{ let y = x.clone(); drop(y); String::from(\"c\") }",
    "Copy": "{ let y = x; let z = x; let _ = (y, z); String::from(\"cc\") }",
    "Debug": "format!(\"{:?}\", x)",
    "PartialEq": "format!(\"{}\", x == x)",
    "PartialOrd": "format!(\"{}\", x < x)",
}


class Gen:
    # The one family to make, or all.
    only = None

    def __init__(self, seed, slips=True):
        self.build(seed, 0)
        self.slips = False
        if not slips:
            return
        # The same program with one slip, more often in the functions and calls.
        r = random.Random(f"slip {seed}")
        if r.randrange(3):
            first = 1 if r.randrange(5) == 0 else self.before + 1
            self.build(seed, r.randint(min(first, self.choices), self.choices))
            self.slips = True

    def build(self, seed, slip_at):
        self.r = random.Random(seed)
        # The number of the choice that is a slip, if any.
        self.slip_at = slip_at
        self.choices = 0
        self.items = []
        self.main = []
        self.names = 0
        self.own = {}
        self.impls = {}
        self.structs()
        self.traits()
        self.before = self.choices
        for _ in range(self.r.randint(2, 4)):
            self.r.choice([getattr(self, self.only)] if self.only else [
                self.generic, self.generic, self.assoc, self.assoc, self.mixes, self.convs, self.made,
                self.closures, self.closures, self.lifetimes, self.lends, self.objects, self.holder,
                self.returned, self.compared, self.signed, self.signed, self.borrows, self.borrows, self.borrows, self.borrows,
            ])()

    def slip(self):
        self.choices += 1
        return self.choices == self.slip_at

    def one(self, good, all_):
        """One of `good`, or for a slip any of `all_`."""
        good = list(good)
        return self.r.choice(list(all_) if self.slip() or not good else good)

    def name(self, start):
        self.names += 1
        return f"{start}{self.names}"

    def some(self, all_, most):
        return self.r.sample(all_, self.r.randint(0, min(most, len(all_))))

    # Types.

    def structs(self):
        for name in ["A", "B"]:
            traits = set(self.some(["Clone", "PartialEq", "Default"], 3)) | {"Debug"}
            if "Clone" in traits and self.r.randrange(2):
                traits.add("Copy")
            inner = "i32" if "Copy" in traits else self.r.choice(["i32", "String"])
            self.own[name] = (inner, traits)
            self.items.append(f"#[derive({', '.join(sorted(traits))})]\nstruct {name}({inner});")
        traits = {"Debug", "Clone"} | set(self.some(["Copy", "PartialEq"], 2))
        self.own["W"] = (None, traits)
        self.items.append(f"#[derive({', '.join(sorted(traits))})]\nstruct W<T>(T);")
        self.types = ["i32", "bool", "String", "Vec<i32>", "&'static str", "A", "B", "W<A>", "W<i32>", "W<String>"]

    def value(self, ty):
        if ty in VALUES:
            return self.r.choice(VALUES[ty])
        if ty.startswith("W<"):
            return f"W({self.value(ty[2:-1])})"
        return f"{ty}({self.value(self.own[ty][0])})"

    def has(self, ty, bound):
        if bound == "Sized":
            return True
        if bound in STD:
            if ty in BASE:
                return bound in BASE[ty]
            if ty.startswith("W<"):
                return bound in self.own["W"][1] and self.has(ty[2:-1], bound)
            return bound in self.own[ty][1]
        return (ty, bound) in self.impls

    def fits(self, bounds, among=None):
        return [ty for ty in among or self.types if all(self.has(ty, one) for one in bounds)]

    def pick(self, bounds):
        return self.one(self.fits(bounds), self.types)

    # Traits, with their impls.

    def traits(self):
        r = self.r
        self.super = self.some(["Clone", "Debug"], 1)
        above = ": " + " + ".join(self.super) if self.super else ""
        more = "\n    fn twice(&self) -> String {\n        format!(\"{}{}\", self.show(), self.show())\n    }" if r.randrange(2) else ""
        self.items.append(f"trait Show{above} {{\n    fn show(&self) -> String;{more}\n}}")
        self.twice = bool(more)
        for ty in self.chosen(self.fits(self.super), 4):
            self.implement("Show", ty, f"    fn show(&self) -> String {{\n        String::from(\"{len(ty)}\")\n    }}")
        if r.randrange(2):
            bound = r.choice(["Show", "Debug"])
            need = " + ".join(sorted({bound, *self.super} if not self.slip() else {bound}))
            body = "self.0.show()" if bound == "Show" else "format!(\"{:?}\", self.0)"
            self.items.append(f"impl<T> Show for W<T> where T: {need} {{\n    fn show(&self) -> String {{\n        {body}\n    }}\n}}")
            for ty in ["W<A>", "W<i32>", "W<String>"]:
                self.impls.pop((ty, "Show"), None)
                self.items = [one for one in self.items if not one.startswith(f"impl Show for {ty} ")]
                if self.has(ty[2:-1], bound) and all(self.has(ty, one) for one in self.super):
                    self.impls[ty, "Show"] = True

        self.out_bounds = self.some(["Clone", "Debug", "PartialEq", "Show"], 2)
        out = ": " + " + ".join(self.out_bounds) if self.out_bounds else ""
        self.items.append(f"trait Item {{\n    type Out{out};\n    fn get(&self) -> Self::Out;\n}}")
        for ty in self.chosen(self.types, 4):
            out = self.pick(self.out_bounds)
            gives = self.value(out if not self.slip() else r.choice(self.types))
            self.implement("Item", ty, f"    type Out = {out};\n    fn get(&self) -> {r.choice(['Self::Out', out])} {{\n        {gives}\n    }}", out)

        self.items.append("trait Mix<Rhs = Self> {\n    type Sum;\n    fn mix(self, other: Rhs) -> Self::Sum;\n}")
        self.mix = []
        for ty in self.chosen(self.types, 3):
            for rhs in dict.fromkeys([ty, r.choice(self.types)]):
                out = r.choice([ty, "bool", "String"])
                gives = "self" if out == ty else self.value(out)
                arg = "" if rhs == ty and r.randrange(2) else f"<{rhs}>"
                self.items.append(f"impl Mix{arg} for {ty} {{\n    type Sum = {out};\n    fn mix(self, other: {rhs}) -> {out} {{\n        drop(other);\n        {gives}\n    }}\n}}")
                self.mix.append((ty, rhs, out))

        self.items.append("trait Conv<T> {\n    fn conv(&self) -> T;\n}")
        self.conv = []
        for ty in self.chosen(self.types, 3):
            for to in self.chosen(self.types, 2):
                self.items.append(f"impl Conv<{to}> for {ty} {{\n    fn conv(&self) -> {to} {{\n        {self.value(to)}\n    }}\n}}")
                self.conv.append((ty, to))

        self.make_bounds = r.sample(["Clone", "Debug", "PartialEq", "Show"], r.randint(1, 2))
        self.items.append(f"trait Make {{\n    fn make(&self) -> impl {' + '.join(self.make_bounds)};\n}}")
        for ty in self.chosen(self.types, 3):
            to = self.pick(self.make_bounds)
            self.implement("Make", ty, f"    fn make(&self) -> impl {' + '.join(self.make_bounds)} {{\n        {self.value(to)}\n    }}")

    def chosen(self, types, most):
        return self.r.sample(types, min(len(types), self.r.randint(1, most)))

    def implement(self, name, ty, body, gives=True):
        self.items.append(f"impl {name} for {ty} {{\n{body}\n}}")
        self.impls[ty, name] = gives

    def use(self, bounds, extra=()):
        """A `String` from `x`, by one of its bounds."""
        uses = dict(USES)
        uses["Show"] = "x.show()"
        uses.update(extra)
        good = [one for one in bounds if one in uses]
        if "Copy" in bounds:
            good.append("Clone")
        if "Show" in bounds:
            good += self.super
        if not good and not self.slip():
            return "{ drop(x); String::from(\"n\") }"
        return uses[self.one(good, uses)]

    def where(self, name, bounds):
        """Generics and a `where`, in one of the ways to write them."""
        text = " + ".join(bounds)
        if not bounds:
            return f"<{name}>", ""
        if self.r.randrange(2):
            return f"<{name}: {text}>", ""
        return f"<{name}>", f" where {name}: {text}"

    # Functions, with calls.

    def call(self, text):
        self.main.append(f'println!("{{:?}}", {text});')

    def generic(self):
        f = self.name("f")
        bounds = self.some(STD + ["Show"], 3)
        args = [self.value(self.pick(bounds)) for _ in range(2)]
        if self.r.randrange(3) == 0 and bounds:
            self.items.append(f"fn {f}(x: impl {' + '.join(bounds)}) -> String {{\n    {self.use(bounds)}\n}}")
        else:
            params, where = self.where("T", bounds)
            ref = self.r.randrange(3) == 0
            body = self.use([one for one in bounds if one != "Copy"]) if ref else self.use(bounds)
            self.items.append(f"fn {f}{params}(x: {'&' if ref else ''}T) -> String{where} {{\n    {body}\n}}")
            args = [("&" if ref else "") + one for one in args]
        for one in args:
            self.call(f"{f}({one})")

    def assoc(self):
        f = self.name("a")
        with_item = [ty for ty in self.types if (ty, "Item") in self.impls]
        ty = self.one(with_item, self.types)
        out = self.impls.get((ty, "Item"), "i32")
        kind = self.r.randrange(4)
        if kind == 0:
            to = out if not self.slip() else self.r.choice(self.types)
            head, where, known = "<T>", f" where T: Item<Out = {to}>", [one for one in STD if self.has(to, one)]
        elif kind == 1:
            known = [one for one in STD + ["Show"] if one != "Default" and self.has(out, one)]
            known = self.r.sample(known, min(len(known), 2))
            more = f", T::Out: {' + '.join(known)}" if known else ""
            head, where = "<T>", f" where T: Item{more}"
        elif kind == 2:
            head, where, known = "<T: Item>", "", []
        else:
            extra = self.r.choice([one for one in STD if self.has(out, one)] or ["Clone"])
            head, where, known = "<T, U>", f" where T: Item<Out = U>, U: {extra}", [extra]
        ret, body = "String", self.use(sorted(set(known) | set(self.out_bounds)))
        if self.r.randrange(4) == 0:
            ret, body = "T::Out" if not self.slip() else out, "x"
        self.items.append(f"fn {f}{head}(t: &T) -> {ret}{where} {{\n    let x = t.get();\n    {body}\n}}")
        text = f"{f}(&{self.value(ty)})"
        if ret != "String" and not self.has(out, "Debug"):
            self.main.append(f"let _ = {text};")
        else:
            self.call(text)

    def mixes(self):
        f = self.name("m")
        ty, rhs, out = self.r.choice(self.mix)
        kind = self.r.randrange(4)
        if kind == 0:
            # `T: Mix` is `T: Mix<T>`.
            good = [one for one in self.mix if one[0] == one[1]] or [(ty, rhs, out)]
            ty, rhs, out = self.one(good, self.mix)
            head, args, given = "<T: Mix>", "a: T, b: T", "T::Sum"
        elif kind == 1:
            head, args, given = "<T, R>", "a: T, b: R", "<T as Mix<R>>::Sum"
        elif kind == 2:
            head, args, given = "<T>", f"a: T, b: {rhs}", "T::Sum"
        else:
            head, args, given = "", f"a: {ty}, b: {rhs}", out
        where = {1: " where T: Mix<R>", 2: f" where T: Mix<{rhs}>"}.get(kind, "")
        self.items.append(f"fn {f}{head}({args}) -> {given}{where} {{\n    a.mix(b)\n}}")
        if self.slip():
            rhs = self.r.choice(self.types)
        self.shown(out, f"{f}({self.value(ty)}, {self.value(rhs)})")

    def shown(self, ty, text):
        if self.has(ty, "Debug"):
            self.call(text)
        else:
            self.main.append(f"let _ = {text};")

    def convs(self):
        ty, to = self.r.choice(self.conv)
        kind = self.r.randrange(3)
        v = self.name("v")
        if kind == 0:
            # Which `T` is meant is known only by the `let`.
            note = f": {to}" if not self.slip() else ""
            self.main.append(f"let {v}{note} = {self.value(ty)}.conv();")
            self.main.append(f"let _ = {v};")
            return
        f = self.name("c")
        if kind == 1:
            self.items.append(f"fn {f}<T, U>(x: &T) -> U where T: Conv<U> {{\n    x.conv()\n}}")
            if self.slip():
                to = self.r.choice(self.types)
            self.shown(to, f"{f}::<{ty}, {to}>(&{self.value(ty)})")
        else:
            others = [one for other, one in self.conv if other == ty]
            other = self.r.choice(others)
            self.items.append(f"fn {f}<T>(x: &T) -> {to} where T: Conv<{to}> + Conv<{other}> {{\n    let y: {other} = x.conv();\n    drop(y);\n    x.conv()\n}}")
            self.shown(to, f"{f}(&{self.value(ty)})")

    def made(self):
        ty = self.one([ty for ty in self.types if (ty, "Make") in self.impls], self.types)
        f = self.name("k")
        self.items.append(f"fn {f}(m: &impl Make) -> String {{\n    let x = m.make();\n    {self.use(self.make_bounds)}\n}}")
        self.call(f"{f}(&{self.value(ty)})")

    def returned(self):
        f = self.name("r")
        bounds = self.r.sample(["Clone", "Debug", "PartialEq", "Show"], self.r.randint(1, 2))
        kind = self.r.randrange(3)
        want = " + ".join(bounds)
        if kind == 0:
            head, arg, body = "", "", self.value(self.pick(bounds))
        elif kind == 1:
            inner = [one for one in bounds] if not self.slip() else []
            head, arg, body = f"<T{': ' if inner else ''}{' + '.join(inner)}>", "x: T", "x"
        else:
            inner = [one for one in bounds if one != "Show"] + (["Show", *self.super] if "Show" in bounds else [])
            inner = sorted(set(inner)) if not self.slip() else inner[:1]
            head, arg, body = f"<T: {' + '.join(inner)}>", "x: T", "W(x)"
        self.items.append(f"fn {f}{head}({arg}) -> impl {want} {{\n    {body}\n}}")
        given = self.value(self.pick(bounds)) if kind else ""
        v = self.name("v")
        self.main.append(f"let {v} = {f}({given});")
        self.main.append(f"println!(\"{{}}\", {{ let x = {v}; {self.use(bounds)} }});")

    def closures(self):
        f, v = self.name("g"), self.name("v")
        kind = self.r.randrange(6)
        ty = self.r.choice(self.types)
        fn = self.r.choice(["Fn", "FnMut", "FnOnce"])
        mut = "mut " if fn == "FnMut" or fn == "FnOnce" and self.r.randrange(3) == 0 else ""
        if kind == 0:
            calls = "f(x)" if fn == "FnOnce" and not self.slip() else "{ f(x.clone()); f(x) }"
            need = " + Clone" if "clone" in calls else ""
            ty = self.pick(["Clone"])
            self.items.append(f"fn {f}<T, U, F>(x: T, {mut}f: F) -> U where T: Sized{need}, F: {fn}(T) -> U {{\n    {calls}\n}}")
            self.main.append(f"let mut {v} = 0;")
            body = {"Fn": "", "FnMut": f"{v} += 1; ", "FnOnce": f"{v} += 1; "}[fn if not self.slip() else "FnMut"]
            self.call(f"{f}({self.value(ty)}, |x| {{ {body}drop(x); 5 }})")
            self.call(v)
        elif kind == 1:
            # The closure moves what it caught.
            good = ["FnOnce"] if not self.has(ty, "Clone") else ["FnOnce", "Fn"]
            fn = self.one(good, ["Fn", "FnMut", "FnOnce"])
            body = v if fn == "FnOnce" else f"{v}.clone()" if not self.slip() else v
            mut = "mut " if fn == "FnMut" else ""
            self.items.append(f"fn {f}<R>({mut}f: impl {fn}() -> R) -> R {{\n    f()\n}}")
            self.main.append(f"let {v} = {self.value(ty)};")
            self.shown(ty, f"{f}({self.r.choice(['', 'move '])}|| {body})")
            if self.slip():
                self.main.append(f"drop({v});")
        elif kind == 2:
            # A reference in and out: the closure must hold for every lifetime. With one in `T`,
            # rustc asks less of a borrow that the closure gives instead of `x`.
            ty = self.r.choice([one for one in self.types if "&" not in one])
            call = self.r.choice(["Fn(&T) -> &T", "for<'x> Fn(&'x T) -> &'x T"])
            self.items.append(f"fn {f}<T, F>(x: &T, f: F) -> &T where F: {call} {{\n    f(x)\n}}")
            self.main.append(f"let {v} = {self.value(ty)};")
            other = self.name("v")
            self.main.append(f"let {other} = {self.value(ty)};")
            gives = "x" if not self.slip() else f"&{other}"
            self.main.append(f"let _ = ({f}(&{v}, |x| {gives}), &{other});")
        elif kind == 3:
            to = self.r.choice(["i32", "String", "bool"])
            wrong = self.r.choice(self.types) if self.slip() else to
            self.items.append(f"fn {f}(n: {ty}) -> impl {fn}() -> {to} {{\n    move || {{ let _ = &n; {self.value(wrong)} }}\n}}")
            self.main.append(f"let mut {v} = {f}({self.value(ty)});")
            self.call(f"{v}()")
            if fn != "FnOnce" or self.slip():
                self.call(f"{v}()")
        elif kind == 4:
            bound = self.r.choice(["Clone", "Debug", "Show"])
            to = self.pick([bound])
            self.items.append(f"fn {f}<F, U>(f: F) -> String where F: Fn({ty}) -> U, U: {bound} {{\n    let x = f({self.value(ty)});\n    {self.use([bound])}\n}}")
            self.call(f"{f}(|_| {self.value(to)})")
        else:
            self.items.append(f"fn {f}(f: &dyn Fn({ty}) -> {ty}, x: {ty}) -> {ty} {{\n    f(x)\n}}")
            self.shown(ty, f"{f}(&|x| {'x' if not self.slip() else self.value(self.r.choice(self.types))}, {self.value(ty)})")

    def lifetimes(self):
        f, a, b = self.name("l"), self.name("v"), self.name("v")
        ty = self.r.choice(self.types)
        kind = self.r.randrange(4)
        result = self.name("v")
        if kind == 0:
            gives = "x" if not self.slip() else "y"
            self.items.append(f"fn {f}<'a, 'b, T>(x: &'a T, y: &'b T) -> &'a T {{\n    let _ = y;\n    {gives}\n}}")
        elif kind == 1:
            outlives = ": 'a" if not self.slip() else ""
            self.items.append(f"fn {f}<'a, 'b{outlives}, T>(x: &'a T, y: &'b T) -> &'a T {{\n    let _ = x;\n    y\n}}")
        elif kind == 2:
            bound = " + 'a" if not self.slip() else ""
            self.items.append(f"fn {f}<'a, T: Debug{bound}>(x: &'a T, y: &T) -> Box<dyn Debug + 'a> {{\n    let _ = y;\n    Box::new(x)\n}}")
        else:
            self.items.append(f"fn {f}<'a, T: Debug>(x: &'a T, y: &T) -> impl Debug {{\n    let _ = y;\n    {'x' if not self.slip() else 'y'}\n}}")
        self.main.append(f"let {a} = {self.value(ty)};")
        # `y` may go before the result, where only `x` is held.
        short = self.r.randrange(2) and kind not in (1, 3)
        inner = f"let {b} = {self.value(ty)}; {f}(&{a}, &{b})" if short else f"{f}(&{a}, &{a})"
        self.main.append(f"let {result} = {{ {inner} }};")
        if self.slip():
            self.main.append(f"drop({a});")
        self.shown(ty, result) if kind < 2 else self.call(result)

    def lends(self):
        if not any("trait Lend" in one for one in self.items):
            if self.r.randrange(2):
                self.items.append("trait Lend {\n    type Ref<'x>: Debug where Self: 'x;\n    fn lend<'x>(&'x self) -> Self::Ref<'x>;\n}")
                self.lend = ("", "<'x>", "<'x>", "&'x self", "Self::Ref<'x>")
            else:
                self.items.append("trait Lend<'x> {\n    type Ref: Debug;\n    fn lend(&'x self) -> Self::Ref;\n}")
                self.lend = ("<'x>", "", "", "&'x self", "Self::Ref")
            outer, on_type, on_fn, me, gives = self.lend
            self.lent = self.chosen(self.fits(["Debug"]), 3)
            for ty in self.lent:
                to, body = self.r.choice([(f"&'x {ty}", "self"), ("i32", "1"), (f"Option<&'x {ty}>", "Some(self)")])
                static = to.replace("'x", "'static") if self.slip() else to
                where = " where Self: 'x" if on_type else ""
                self.items.append(f"impl{outer} Lend{outer} for {ty} {{\n    type Ref{on_type} = {static}{where};\n    fn lend{on_fn}({me}) -> {gives} {{\n        {body}\n    }}\n}}")
        f, v, w = self.name("n"), self.name("v"), self.name("v")
        ty = self.one(self.lent, self.types)
        if self.lend[0]:
            head = self.r.choice(["<'x, T: Lend<'x>>(x: &'x T) -> T::Ref", "<'x, T>(x: &'x T) -> <T as Lend<'x>>::Ref where T: Lend<'x>"])
        else:
            head = self.r.choice(["<T: Lend>(x: &T) -> T::Ref<'_>", "<'x, T>(x: &'x T) -> <T as Lend>::Ref<'x> where T: Lend"])
        self.items.append(f"fn {f}{head} {{\n    x.lend()\n}}")
        self.main.append(f"let {v} = {self.value(ty)};")
        self.main.append(f"let {w} = {f}(&{v});")
        if self.slip():
            self.main.append(f"drop({v});")
        self.call(w)

    def objects(self):
        f = self.name("d")
        ty = self.pick(["Show"])
        kind = self.r.randrange(3)
        if "Clone" in self.super and not self.slip():
            return
        if kind == 0:
            self.items.append(f"fn {f}(x: &dyn Show) -> String {{\n    x.show()\n}}")
            self.call(f"{f}(&{self.value(ty)})")
        elif kind == 1:
            self.items.append(f"fn {f}(all: Vec<Box<dyn Show>>) -> String {{\n    all.iter().map(|one| one.show()).collect::<Vec<_>>().join(\",\")\n}}")
            self.call(f"{f}(vec![Box::new({self.value(ty)}), Box::new({self.value(self.pick(['Show']))})])")
        else:
            size = " + ?Sized" if not self.slip() else ""
            self.items.append(f"fn {f}<T: Show{size}>(x: &T) -> String {{\n    x.{'twice' if self.twice else 'show'}()\n}}")
            self.main.append(f"let {f}: Box<dyn Show> = Box::new({self.value(ty)});".replace(f"let {f}", f"let b{f}"))
            self.call(f"{f}(&*b{f})")

    def holder(self):
        h = self.name("H")
        bounds = self.r.sample(["Clone", "Debug", "PartialEq", "Show"], self.r.randint(1, 2))
        text = " + ".join(bounds)
        on_struct = self.r.randrange(3) == 0
        where = f" where T: {text}" if on_struct else ""
        self.items.append(f"struct {h}<T>{where} {{\n    x: T,\n}}")
        inner = bounds if not (on_struct and self.slip()) else bounds[:1]
        self.items.append(f"impl<T: {' + '.join(inner)}> {h}<T> {{\n    fn go(self) -> String {{\n        let x = self.x;\n        {self.use(inner)}\n    }}\n}}")
        self.call(f"{h} {{ x: {self.value(self.pick(bounds))} }}.go()")

    def compared(self):
        """Results that can be compared: `impl PartialEq` is `impl PartialEq<Self>`."""
        f, own, held = self.name("p"), self.name("v"), self.name("v")
        trait = self.r.choice(["PartialEq", "PartialEq", "PartialOrd"])
        ty = self.pick([trait])
        kind = self.r.randrange(4)
        more = self.r.choice(["", " + Debug", " + Clone"])
        if kind == 0:
            self.items.append(f"fn {f}<T: {trait}{more}>(x: &T) -> impl {trait}{more} {{\n    x\n}}")
        elif kind == 1:
            self.items.append(f"fn {f}<'a, 'b, T: {trait}{more}>(x: &'a T, y: &'b T) -> impl {trait}{more} {{\n    (x, y)\n}}")
        elif kind == 2:
            body = "x.chars().next()" if not self.slip() else "x.chars()"
            self.items.append(f"fn {f}(x: &str) -> impl {trait}{more} {{\n    {body}\n}}")
            ty = "String"
        else:
            self.items.append(f"fn {f}(x: &{ty}) -> impl {trait}{more} {{\n    {self.r.choice(['x', 'Some(x)', 'vec![x]'])}\n}}")
        same = self.name("q")
        op = "==" if trait == "PartialEq" else "<"
        self.items.append(f"fn {same}<T: {trait}>(a: T, b: T) -> bool {{\n    a {op} b\n}}")
        self.main += [f"let {own} = {self.value(ty)};", f"let {held} = {self.value(ty)};"]
        call = lambda one: f"{f}(&{one}, &{own})" if kind == 1 else f"{f}(&{one})"
        other = call(held) if not self.slip() else f"&{held}"
        if self.slip():
            other = f"{{ let {held} = {self.value(ty)}; {call(held)} }}"
        self.call(self.r.choice([
            f"{call(own)} {op} {other}",
            f"{same}({call(own)}, {other})",
            f"vec![{call(own)}] {op} vec![{other}]",
        ]))
        if self.slip():
            self.call(f"{same}({call(own)}, {self.value(ty)})")

    def signed(self):
        """An impl's method whose types are written otherwise than in its trait, and with a slip
        have other lifetimes."""
        if not any("trait Named " in one for one in self.items):
            self.items.append("trait Named {\n    type Ref<'x>;\n}\nimpl Named for String {\n    type Ref<'x> = &'x str;\n}")
            self.items.append("trait Far {\n    type Ref2<'x>;\n}\nimpl Far for String {\n    type Ref2<'x> = <String as Named>::Ref<'x>;\n}")
            self.items.append("trait Of<'t> {\n    type Out;\n}\nimpl<'t> Of<'t> for u8 {\n    type Out = &'t str;\n}")
        generic = self.r.randrange(3) == 0
        ways = ["T::Ref<'x>", "<T as Named>::Ref<'x>"] if generic else ["&'x str", "&'x str", "<String as Named>::Ref<'x>", "<String as Far>::Ref2<'x>", "<u8 as Of<'x>>::Out"]
        shape, value, take = self.r.choice([("{}", "{}", "{}"), ("{}", "{}", "{}"), ("Vec<{}>", "vec![{}]", "{}.into_iter().next().unwrap()"), ("Option<{}>", "Some({})", "{}.unwrap()"), ("({}, i32)", "({}, 1)", "{}.0")])
        named = lambda life: self.r.choice(ways).replace("'x", life)
        lives = {"x": "'a", "y": "'b", "": self.r.choice(["'a", "'b"])}
        own = dict(lives)
        if self.slip():
            at = self.r.choice(["x", "y", ""])
            own[at] = "'b" if own[at] == "'a" else "'a"
        elif not generic and self.r.randrange(4) == 0:
            own[""] = "'static"
        one = next((name for name in "xy" if own[name] == own[""]), None)
        body = take.format(one) if one else "todo!()" if generic else '"fixed"'
        # `at` names both lifetimes: rustc tells those apart that only an associated type has.
        t, m = self.name("Sig"), self.name("m")
        most, bound = ("<'a, 'b, T: Named>", "::<String>") if generic else ("<'a, 'b>", "")
        head = lambda of: f"fn {m}{most}(&self, at: (&'a u8, &'b u8), x: {shape.format(named(of['x']))}, y: {shape.format(named(of['y']))}) -> {named(of[''])}"
        self.items.append(f"trait {t} {{\n    {head(lives)};\n}}")
        self.items.append(f"impl {t} for u8 {{\n    {head(own)} {{\n        {body}\n    }}\n}}")
        v = self.name("v")
        self.main.append(f"let {v} = String::from(\"kept\");")
        given = [value.format(f"{v}.as_str()"), value.format('"lit"')]
        self.call(f"1u8.{m}{bound}((&1, &2), {given[0]}, {given[1]})")

    def borrows(self):
        """A borrow that goes through a trait, a closure or a box, and its owner."""
        f, own, held = self.name("b"), self.name("v"), self.name("v")
        owner = "String::from(\"own\")"
        kind = self.r.randrange(11)
        carrier = self.r.choice(["R<'a>", "S<'a, String>"])
        if kind < 4 and not any(one.startswith("struct R<") for one in self.items):
            self.items += [
                "struct R<'a>(&'a String);",
                "struct S<'a, T>(&'a T);",
                "trait Src {\n    type Part;\n    fn part(&self) -> Self::Part;\n}",
                "impl<'a> Src for R<'a> {\n    type Part = &'a String;\n    fn part(&self) -> &'a String {\n        self.0\n    }\n}",
                "impl<'a, T> Src for S<'a, T> {\n    type Part = Option<&'a T>;\n    fn part(&self) -> Self::Part {\n        Some(self.0)\n    }\n}",
            ]
        make = f"{carrier.split('<')[0]}(&{own})"
        if kind == 0:
            # What it gives may outlive the carrier, not the owner.
            self.items.append(f"fn {f}<T: Src>(t: &T) -> T::Part {{\n    t.part()\n}}")
            get = f"{f}(&{make})"
        elif kind == 1:
            self.items.append(f"fn {f}<T, U>(t: T) -> Vec<U> where T: Src<Part = U> {{\n    vec![t.part(), t.part()]\n}}")
            get = f"{f}({make})"
        elif kind == 2:
            self.items.append(f"fn {f}<T: Src>(t: T) -> impl Fn() -> T::Part {{\n    move || t.part()\n}}")
            get = f"{f}({make})()"
        elif kind == 3:
            lives = " + 'a" if not self.slip() else ""
            self.items.append(f"fn {f}<'a, T>(t: T) -> Box<dyn Src<Part = T::Part> + 'a> where T: Src{lives} {{\n    Box::new(t)\n}}")
            get = f"{f}({make}).part()"
        elif kind == 4:
            self.items.append(f"fn {f}<'a, T>(x: &'a T) -> impl Fn() -> &'a T {{\n    {'move ' if not self.slip() else ''}|| x\n}}")
            get = f"{f}(&{own})()"
        elif kind == 5:
            self.items.append(f"fn {f}(x: &str) -> impl Iterator<Item = char> {{\n    x.chars().rev()\n}}")
            get = f"{f}(&{own})" + self.r.choice([".next()", ".collect::<Vec<char>>()"])
        elif kind == 6:
            # An owned `dyn` without a lifetime holds no borrow.
            life = " + 'a" if not self.slip() else ""
            self.items.append(f"fn {f}<'a, T: Debug>(x: &'a T) -> Box<dyn Fn() -> String{life}> {{\n    Box::new(move || format!(\"{{:?}}\", x))\n}}")
            get = f"{f}(&{own})()"
        elif kind == 7:
            need = "'static" if self.slip() else "Debug"
            self.items.append(f"fn {f}<T: {need}>(x: T) -> T {{\n    x\n}}")
            get = f"{f}(&{own})"
        elif kind == 8:
            # The slot holds what is put in it.
            second = self.name("v")
            life = "'a" if not self.slip() else "'b"
            self.items.append(f"fn {f}<'a, 'b, T>(slot: &mut &'a T, x: &{life} T) {{\n    *slot = x\n}}")
            self.main += [f"let {second} = {owner};", f"let {own} = {owner};", f"let mut {held} = &{second};"]
            if self.slip():
                self.main.append(f"{{ let short = {owner}; {f}(&mut {held}, &short); }}")
            else:
                self.main.append(f"{f}(&mut {held}, &{own});")
            if self.slip():
                self.main.append(f"drop({own});")
            self.call(held)
            return
        elif kind == 9:
            fn = self.r.choice(["Fn", "FnMut", "FnOnce"])
            self.items.append(f"fn {f}<'a, U, F>(x: &'a String, {'mut ' if fn == 'FnMut' else ''}g: F) -> U where F: {fn}(&'a String) -> U {{\n    g(x)\n}}")
            gives = self.r.choice(["x", "Some(x)", "x.as_str()", "(x, 1i32)"])
            get = f"{f}(&{own}, |x| {gives})"
        else:
            # The closure gives what it keeps.
            fn = self.one(["FnOnce"], ["Fn", "FnMut", "FnOnce"])
            self.items.append(f"fn {f}<U>({'mut ' if fn == 'FnMut' else ''}g: impl {fn}() -> U) -> U {{\n    g()\n}}")
            get = f"{f}(move || {{ let y = &{own}; y.clone() }})" if self.slip() else f"{f}(|| &{own})"
        self.main.append(f"let mut {own} = {owner};")
        ends = [f"drop({own});", f"{own}.push('x');", f"{own} = {owner};", f"let moved = {own};"]
        if self.slip():
            # The owner goes first.
            self.main.append(f"let {held} = {{ let {own} = {owner}; {get} }};")
        else:
            self.main.append(f"let {held} = {get};")
        if self.slip():
            self.main.append(self.r.choice(ends))
            self.call(held)
        else:
            self.call(held)
            self.main.append(self.r.choice(ends))

    def parts(self):
        return [("item", one) for one in self.items] + [("main", one) for one in self.main]


def render(parts, name="main"):
    items = [text for kind, text in parts if kind == "item"]
    calls = [f"    {text}" for kind, text in parts if kind == "main"]
    uses = "use std::fmt::Debug;\n" if any("Debug" in re.sub(r"#\[derive.*", "", one) for one in items) else ""
    public = "" if name == "main" else "pub "
    return uses + "\n\n".join([*items, f"{public}fn {name}() {{\n" + "\n".join(calls) + "\n}"]) + "\n"


def spelled(source):
    """The program as shiba writes it: no `for<'x>` (§4.3), no bound on an associated
    type's own lifetime, and `T::Ref<'x>` where Rust may ask for `<T as Tr>::Ref<'x>`."""
    source = re.sub(r"for<'x> Fn\(&'x T\) -> &'x T", "Fn(&T) -> &T", source)
    source = re.sub(r"<(\w+) as \w+>::(\w+)(?=<')", r"\1::\2", source)
    return source.replace(" where Self: 'x", "")


def run(cmd, cwd=None, limit=60):
    env = dict(os.environ, SHIBA_DAEMON="0", SHIBA_INCREMENTAL="0")
    env.setdefault("SHIBA_THREADS", "1")
    try:
        done = subprocess.run(cmd, cwd=cwd, env=env, capture_output=True, text=True, timeout=limit)
        return done.returncode, done.stdout, done.stderr
    except subprocess.TimeoutExpired:
        return -9, "", "timeout"


def package(directory, source):
    src = os.path.join(directory, "src")
    shutil.rmtree(directory, ignore_errors=True)
    os.makedirs(src)
    with open(os.path.join(directory, "shiba.toml"), "w") as out:
        out.write('[package]\nname = "p"\nversion = "0.1.0"\n')
    for name, text in [("main.shiba", spelled(source)), ("main.rs", source)]:
        with open(os.path.join(src, name), "w") as out:
            out.write(text)


def pinned():
    """The repository's rustc, as the programs are elsewhere."""
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    code, out, err = run(["rustc", "--print", "sysroot"], root)
    if code != 0:
        sys.exit(f"traitgen: no rustc: {err}")
    return os.path.join(out.strip(), "bin", "rustc")


class Compare:
    def __init__(self, shibac, work):
        self.shibac = shibac
        self.rustc = pinned()
        # The `KNOWN` that were seen.
        self.met = set()
        self.work = work

    def verdicts(self, source, name):
        """What each compiler says: `ok`, or its errors."""
        d = os.path.join(self.work, name)
        package(d, source)
        code, _, err = run([self.rustc, "--edition", "2024", "--cap-lints", "allow", "--emit", "metadata", "-o", "main.rmeta", "src/main.rs"], d)
        rust = "ok" if code == 0 else errors(err, code, r"error(\[|:)")
        code, out, err = run([self.shibac, "check", "--diag", "human"], d)
        shiba = "ok" if code == 0 else errors(err + out, code, r"error\[")
        return rust, shiba

    def differs(self, source, name):
        """`unsound`, `refused` or `crash` (of either) with both verdicts, `known` for one
        of `KNOWN`, or None."""
        rust, shiba = self.verdicts(source, name)
        return self.kind(source, rust, shiba)

    def kind(self, source, rust, shiba):
        if rust.startswith("crash") or shiba.startswith("crash"):
            return "crash", rust, shiba
        if (rust == "ok") == (shiba == "ok"):
            return None
        kind = "unsound" if shiba == "ok" else "refused"
        for says, other, text, why in KNOWN:
            if re.search(says, rust) and all(re.search(other, one) for one in shiba.split("\n")) and re.search(text, source):
                self.met.add(why)
                return "known", rust, shiba
        return kind, rust, shiba

    def shrink(self, parts, name, kind, code):
        """The parts that are needed for the same difference."""
        done = False
        while not done:
            done = True
            for at in reversed(range(len(parts))):
                less = parts[:at] + parts[at + 1:]
                found = self.differs(render(less), name)
                # The same fault, and not a name that is gone now.
                if found and found[0] == kind and (found[1][:12], found[2][:12]) == code:
                    parts, done = less, False
        return parts


def errors(text, code, start):
    """The errors in `text`, a line for each. Without one that begins as an error of the
    program does, the compiler has failed otherwise."""
    lines = text.splitlines()
    odd = next((line for line in lines if "panicked at" in line or "internal compiler error" in line.lower()), None)
    found = [line.strip() for line in lines if re.match(r"\s*" + start, line) and "aborting due to" not in line]
    if code != 1 or odd or not found:
        return f"crash {code} {odd or (lines or ['no output'])[0]}"
    return "\n".join(found)


def outputs(compare, valid):
    """The seeds whose output differs; each program is a module of one build."""
    d = os.path.join(compare.work, "run")
    # Shiba finds a method also where its trait is not imported, so each program has its own names.
    methods = re.compile(r"\b(show|twice|get|mix|conv|make|lend|m\d+)\b")
    own = lambda seed, parts: methods.sub(lambda name: f"{name[1]}_{seed}", render(parts, "go"))
    mods = [f"mod s{seed} {{\n{own(seed, parts)}}}\n" for seed, parts in valid]
    calls = "".join(f'    println!("@{seed}");\n    s{seed}::go();\n' for seed, _ in valid)
    package(d, "\n".join(mods) + f"\nfn main() {{\n{calls}}}\n")
    code, _, err = run([compare.rustc, "--edition", "2024", "--cap-lints", "allow", "-o", "oracle", "src/main.rs"], d, 300)
    if code != 0:
        return [(None, f"rustc refuses them together: {err[:2000]}")]
    code, want, err = run([os.path.join(d, "oracle")])
    if code != 0:
        return [(None, f"rustc's program: exit {code}: {err[:2000]}")]
    code, got, err = run([compare.shibac, "run", "--diag", "human"], d, 300)
    if code != 0:
        return [(None, f"exit {code}: {err[:2000]}")]
    split = lambda text: dict(part.split("\n", 1) for part in text.split("@")[1:])
    want, got = split(want), split(got)
    if len(want) != len(valid):
        return [(None, f"{len(want)} of {len(valid)} programs ran")]
    return [(seed, f"want {want.get(str(seed))!r} got {got.get(str(seed))!r}") for seed, _ in valid if want.get(str(seed)) != got.get(str(seed))]


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shibac", required=True)
    ap.add_argument("--seeds", default="0-199")
    ap.add_argument("--seconds", type=int, default=0, help="start no more programs after this time")
    ap.add_argument("--only", help="make this family alone, such as `signed`")
    ap.add_argument("--jobs", type=int, default=os.cpu_count() or 2)
    ap.add_argument("--work", help="a folder to make and remove; default: a new one")
    ap.add_argument("--no-shrink", action="store_true")
    ap.add_argument("--show", action="store_true", help="print the programs and compare nothing")
    a = ap.parse_args()
    Gen.only = a.only
    lo, _, hi = a.seeds.partition("-")
    seeds = range(int(lo), int(hi or lo) + 1)
    if a.show:
        for seed in seeds:
            print(f"// seed {seed}\n{render(Gen(seed).parts())}")
        return
    if a.work:
        # Not one that is there: it is removed at the end.
        os.mkdir(a.work)
    work = a.work or tempfile.mkdtemp(prefix="shiba-traitgen-")
    try:
        done = compare_all(a, seeds, Compare(os.path.abspath(a.shibac), work))
    finally:
        shutil.rmtree(work, ignore_errors=True)
    sys.exit(done)


def compare_all(a, seeds, compare):
    end = time.monotonic() + a.seconds if a.seconds else None

    def one(seed):
        if end and time.monotonic() > end:
            return None
        made = Gen(seed)
        parts = made.parts()
        name = f"s{seed}"
        rust, shiba = compare.verdicts(render(parts), name)
        found = compare.kind(render(parts), rust, shiba)
        if not found and rust != "ok" and made.slips:
            whole = Gen(seed, slips=False).parts()
            hidden = compare.differs(render(whole), name)
            if hidden:
                parts, found = whole, hidden
        if found and found[0] not in ("known", "crash") and not a.no_shrink:
            parts = compare.shrink(parts, name, found[0], (found[1][:12], found[2][:12]))
        shutil.rmtree(os.path.join(compare.work, name), ignore_errors=True)
        return seed, parts, rust, shiba, found

    with concurrent.futures.ThreadPoolExecutor(a.jobs) as pool:
        all_ = [one for one in pool.map(one, seeds) if one]
    bad = [one for one in all_ if one[4] and one[4][0] != "known"]
    known = sum(1 for one in all_ if one[4] and one[4][0] == "known")
    order = ["unsound", "crash", "refused"]
    for seed, parts, _, _, (kind, rust, shiba) in sorted(bad, key=lambda one: order.index(one[4][0])):
        print(f"FAIL {kind} seed {seed}\n  rustc:  {rust}\n  shibac: {shiba}\n{render(parts)}")
    valid = [(seed, parts) for seed, parts, rust, shiba, _ in all_ if rust == "ok" and shiba == "ok"]
    wrong = outputs(compare, valid) if valid else []
    for seed, text in wrong:
        print(f"FAIL output seed {seed}: {text}")
    print(f"{len(all_)} programs: {len(valid)} run, {sum(1 for one in all_ if one[2] != 'ok')} invalid, {len(bad) + len(wrong)} differ, {known} known differences")
    for *_, why in KNOWN:
        if why not in compare.met:
            print(f"not seen in these programs: {why}")
    # A run that compared nothing proves nothing.
    return 1 if bad or wrong or not valid or len(valid) == len(all_) else 0


if __name__ == "__main__":
    main()
