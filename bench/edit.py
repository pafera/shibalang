#!/usr/bin/env python3
"""The CPU time of `check` after a one-line edit in a large package, against
that of the first check and another compiler's.

  python3 bench/edit.py --shibac PATH [--share 0.4] [--baseline PATH]
      [--limit 1.25] [--modules 340] [--edits 5] [--work DIR]

Writes a package of about 50,000 lines from a fixed seed: generic functions
that call associated functions of their bounds, impls of generic traits,
matches and tests. Each compiler has a copy of its own with a warm cache. Then
the body of one private function gets a new line, another each time, as the
cache knows a text it has seen, and the compilers take turns. The median of
user+sys counts, without the daemon. Fails when this tree's is more than
`--share` of its own first check, which holds also where the baseline is as
slow, or more than `--limit` times the baseline's. And when a check did not
run: a type error in the same place, and one in a test, has to be reported
first. A baseline that cannot check the package, as the language has changed
since, is left out.
"""
import argparse
import os
import random
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading

TYPES = ["i32", "i64", "bool", "String"]
VALUES = {"i32": "7", "i64": "9", "bool": "true", "String": 'String::from("s")'}

COMMON = """//! The traits that every module implements.

pub trait Make {
    fn make() -> Self
}

pub trait Turn<T> {
    fn turn(&self) -> T
}

pub trait Part {
    type Out
    fn part(&self) -> Self::Out
}

pub trait Size {
    fn size(&self) -> i64

    fn twice(&self) -> i64 {
        self.size() * 2
    }
}
""" + "".join(f"""
impl Make for {ty} {{
    fn make() -> {ty} {{
        {VALUES[ty]}
    }}
}}
""" for ty in TYPES)


def module(at, r):
    """One module of about 150 lines; it uses the one before."""
    out = ["use common::{Make, Part, Size, Turn}", ""]
    if at:
        out += [f"use m{at - 1:04}::Item{at - 1}", ""]
    fields = [r.choice(TYPES) for _ in range(r.randint(3, 6))]
    out += [f"pub struct Item{at} {{", *(f"    f{i}: {ty}" for i, ty in enumerate(fields)), "}", ""]
    made = ", ".join(f"f{i}: Make::make()" for i in range(len(fields)))
    out += [f"impl Make for Item{at} {{", f"    fn make() -> Item{at} {{", f"        Item{at} {{ {made} }}", "    }", "}", ""]
    for ty in TYPES:
        out += [f"impl Turn<{ty}> for Item{at} {{", f"    fn turn(&self) -> {ty} {{", f"        {VALUES[ty]}", "    }", "}", ""]
    part = r.choice(TYPES)
    out += [f"impl Part for Item{at} {{", f"    type Out = {part}", f"    fn part(&self) -> {part} {{", f"        {VALUES[part]}", "    }", "}", ""]
    out += [f"impl Size for Item{at} {{", "    fn size(&self) -> i64 {", f"        {r.randint(1, 99)}", "    }", "}", ""]
    cases = r.randint(4, 7)
    out += [f"pub enum Case{at} {{", *(f"    C{i}({r.choice(TYPES)})" for i in range(cases)), "    Rest", "}", ""]
    out += [f"pub fn case{at}(case: &Case{at}) -> i64 {{", "    match case {", *(f"        Case{at}::C{i}(_) => {r.randint(1, 99)}" for i in range(cases)), f"        Case{at}::Rest => 0", "    }", "}", ""]
    for i in range(3):
        out += [f"pub fn made{at}_{i}<T, U>(more: bool) -> (T, U) where T: Make + Size, U: Make {{",
                "    let first = T::make()", "    if more && first.twice() > 3 {", "        return (T::make(), U::make())", "    }", "    (first, U::make())", "}", ""]
        out += [f"pub fn turned{at}_{i}<T, U>(from: &T) -> U where T: Turn<U> + Part, T::Out: Make, U: Make {{",
                "    let _ = <T::Out>::make()" if i == 0 else "    let _ = from.part()", "    let _ = U::make()", "    from.turn()", "}", ""]
    out += [f"fn edited{at}(limit: i64) -> i64 {{", "    let mut total = 0", "    let mut index = 0", "    while index < limit {",
            "        total += if index % 2 == 0 { index } else { 1 }", "        index += 1", "    }", "    total", "}", ""]
    before = f"Item{at - 1}" if at else f"Item{at}"
    out += [f"pub fn all{at}() -> i64 {{", f"    let pair: (Item{at}, {before}) = made{at}_0(true)", f"    let turned: String = turned{at}_1(&pair.0)",
            f"    edited{at}(turned.len() as i64) + case{at}(&Case{at}::Rest) + pair.1.size()", "}", ""]
    for i in range(2):
        ty = r.choice(TYPES)
        out += ["#[test]", f"fn makes_{i}() {{", f"    let pair: (Item{at}, {ty}) = made{at}_{i}(false)", f"    let turned: {ty} = turned{at}_{i}(&pair.0)", "    let _ = turned", f"    assert(edited{at}(4) > 0)", "}", ""]
    return "\n".join(out)


def generate(home, modules):
    r = random.Random(26)
    os.makedirs(os.path.join(home, "src"))
    lines = 0
    texts = {"common": COMMON, "main": f"fn main() {{\n    println(\"{{}}\", m{modules - 1:04}::all{modules - 1}())\n}}\n"}
    texts.update((f"m{at:04}", module(at, r)) for at in range(modules))
    for name, text in texts.items():
        lines += text.count("\n")
        with open(os.path.join(home, "src", name + ".shiba"), "w") as file:
            file.write(text)
    with open(os.path.join(home, "shiba.toml"), "w") as file:
        file.write('[package]\nname = "bench"\nversion = "0.1.0"\n')
    return lines


def check(shibac, home):
    """The exit code, the CPU-s and what it said."""
    env = dict(os.environ, SHIBA_DAEMON="0")
    env.pop("SHIBA_INCREMENTAL", None)
    with tempfile.TemporaryFile() as said:
        child = subprocess.Popen([shibac, "check"], cwd=home, env=env, stdout=said, stderr=said)
        watch = threading.Timer(600, child.kill)
        watch.start()
        _, status, used = os.wait4(child.pid, 0)
        watch.cancel()
        child.returncode = -os.WTERMSIG(status) if os.WIFSIGNALED(status) else os.WEXITSTATUS(status)
        said.seek(0)
        return child.returncode, used.ru_utime + used.ru_stime, said.read().decode(errors="replace")


def fail(text):
    sys.exit(f"edit: {text}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shibac", required=True)
    ap.add_argument("--share", type=float, default=0.4)
    ap.add_argument("--baseline")
    ap.add_argument("--limit", type=float, default=1.25)
    ap.add_argument("--modules", type=int, default=340)
    ap.add_argument("--edits", type=int, default=5)
    ap.add_argument("--work", help="a folder to make and remove; default: a new one")
    a = ap.parse_args()
    if a.edits < 3:
        fail("a median needs at least 3 edits")
    if a.work:
        # Not one that is there: it is removed at the end.
        os.mkdir(a.work)
    work = a.work or tempfile.mkdtemp(prefix="shiba-edit-")
    try:
        measure(a, work)
    finally:
        shutil.rmtree(work, ignore_errors=True)


def measure(a, work):
    compilers = {"this": os.path.abspath(a.shibac)}
    if a.baseline:
        compilers["baseline"] = os.path.abspath(a.baseline)
    at = a.modules // 2
    line = "    let mut total = 0\n"
    test = "    let _ = turned\n"
    texts, times, cold = {}, {}, {}

    def edit(name, after, new):
        path = os.path.join(work, name, "src", f"m{at:04}.shiba")
        with open(path, "w") as file:
            file.write(texts[name].replace(after, after + new, 1))

    for name, shibac in list(compilers.items()):
        home = os.path.join(work, name)
        lines = generate(home, a.modules)
        with open(os.path.join(home, "src", f"m{at:04}.shiba")) as file:
            texts[name] = file.read()
        if texts[name].count(line) != 1 or test not in texts[name]:
            fail("a line to edit is not there")
        code, cold[name], said = check(shibac, home)
        if code == 1 and name == "baseline":
            print(f"baseline: LEFT OUT, it cannot check the package\n{said[-1000:]}")
            del compilers[name]
            continue
        if code != 0:
            fail(f"{name}: the package does not check (exit {code})\n{said[-3000:]}")
        for after in (line, test):
            edit(name, after, "    let wrong: bool = 1\n")
            code, _, said = check(shibac, home)
            if code != 1 or f"m{at:04}" not in said or "E0710" not in said:
                fail(f"{name}: a type error was not reported (exit {code})\n{said[-3000:]}")
        print(f"{name}: {lines} lines, first check {cold[name]:.2f} CPU-s")
        times[name] = []
    for turn in range(a.edits):
        for name, shibac in compilers.items():
            edit(name, line, f"    let _ = {1000 + turn}\n")
            code, used, said = check(shibac, os.path.join(work, name))
            if code != 0:
                fail(f"{name}: `check` failed after edit {turn + 1} (exit {code})\n{said[-3000:]}")
            times[name].append(used)
    middle = {name: statistics.median(all_) for name, all_ in times.items()}
    for name, all_ in times.items():
        share = middle[name] / cold[name]
        print(f"{name}: edit {middle[name]:.2f} CPU-s, {share:.2f} of the first check ({' '.join(f'{one:.2f}' for one in all_)})")
    after = f"check after an edit takes {middle['this']:.2f} CPU-s"
    if middle["this"] > cold["this"] * a.share:
        fail(f"{after}, more than {a.share} of the first check's {cold['this']:.2f}")
    if "baseline" in middle and middle["this"] > middle["baseline"] * a.limit:
        fail(f"{after}, more than {a.limit}x the baseline's {middle['baseline']:.2f}")


if __name__ == "__main__":
    main()
