#!/usr/bin/env python3
"""Random drop-order programs, compared with rustc.

Each program builds values with `Drop`s that print, moves them, matches
enums, captures them in closures and loops, and panics at every step in
turn under `catch_unwind`, so every drop on every panic edge is checked.

  python3 scripts/dropgen.py --shibac target/release/shibac [--seeds 0-49]
      [--work /tmp/dropgen] [--modes dev,rel,relcl,devllvm] [--keep]

Prints `ok seed` or the first difference; exits 1 on any.
"""
import argparse
import os
import random
import shutil
import subprocess
import sys

HEADER = """use std::panic;
use std::sync::atomic::{AtomicU32, Ordering};

static STEP: AtomicU32 = AtomicU32::new(0);
static AT: AtomicU32 = AtomicU32::new(0);

struct D(u32);

impl Drop for D {
    fn drop(&mut self) {
        println!("d{}", self.0);
    }
}

enum E {
    A(D),
    B(D, D),
    C,
}

struct S {
    a: D,
    b: D,
}

trait T {
    fn id(&self) -> u32;
}

impl T for D {
    fn id(&self) -> u32 {
        self.0
    }
}

fn step() -> u32 {
    let n = STEP.fetch_add(1, Ordering::SeqCst);
    if n == AT.load(Ordering::SeqCst) {
        panic!("step {}", n);
    }
    n
}

fn mk(id: u32) -> D {
    step();
    D(id)
}

fn take(d: D) -> u32 {
    step();
    d.0
}
"""


class Gen:
    def __init__(self, seed):
        self.r = random.Random(seed)
        self.next_id = 0
        self.names = 0

    def id(self):
        self.next_id += 1
        return self.next_id

    def name(self):
        self.names += 1
        return f"v{self.names}"

    def block(self, depth, live, out, ind):
        for _ in range(self.r.randint(2, 6 if depth == 0 else 3)):
            self.stmt(depth, live, out, ind)

    def stmt(self, depth, live, out, ind):
        r = self.r
        p = ind * " "
        ds = [v for v, k in live.items() if k == "D"]
        ss = [v for v, k in live.items() if k == "S"]
        es = [v for v, k in live.items() if k == "E"]
        choice = r.randrange(16)
        if choice == 0:
            n = self.name()
            out.append(f"{p}let {n} = D({self.id()});")
            live[n] = "D"
        elif choice == 1:
            n = self.name()
            out.append(f"{p}let {n} = mk({self.id()});")
            live[n] = "D"
        elif choice == 2:
            n = self.name()
            out.append(f"{p}let {n} = S {{ a: mk({self.id()}), b: mk({self.id()}) }};")
            live[n] = "S"
        elif choice == 3:
            n = self.name()
            kind = r.randrange(3)
            if kind == 0:
                v = f"E::A(mk({self.id()}))"
            elif kind == 1:
                v = f"E::B(D({self.id()}), mk({self.id()}))"
            else:
                v = "E::C"
            alt = f"E::A(D({self.id()}))"
            out.append(f"{p}let {n} = if step() % 2 == 0 {{ {v} }} else {{ {alt} }};")
            live[n] = "E"
        elif choice == 4 and ds:
            v = r.choice(ds)
            out.append(f"{p}drop({v});")
            del live[v]
        elif choice == 5 and ds:
            v = r.choice(ds)
            out.append(f"{p}take({v});")
            del live[v]
        elif choice == 6 and ss:
            # A partial move: the rest drops field by field.
            v = r.choice(ss)
            n = self.name()
            field = r.choice("ab")
            out.append(f"{p}let {n} = {v}.{field};")
            live[v] = "S-" + field
            live[n] = "D"
        elif choice == 7 and es:
            v = r.choice(es)
            del live[v]
            n = self.name()
            out.append(f"{p}match {v} {{")
            out.append(f"{p}    E::A({n}) => {{")
            out.append(f"{p}        step();")
            out.append(f"{p}        drop({n});")
            out.append(f"{p}    }}")
            out.append(f"{p}    E::B(_, {n}) => {{")
            out.append(f"{p}        let _k = D({self.id()});")
            out.append(f"{p}        step();")
            out.append(f"{p}        take({n});")
            out.append(f"{p}    }}")
            out.append(f"{p}    E::C => {{")
            out.append(f"{p}        step();")
            out.append(f"{p}    }}")
            out.append(f"{p}}}")
        elif choice == 8 and es:
            # Bind by reference: the enum stays whole.
            v = r.choice(es)
            out.append(f"{p}if let E::B(x, _) = &{v} {{")
            out.append(f"{p}    step();")
            out.append(f"{p}    let _ = x.0;")
            out.append(f"{p}}}")
        elif choice == 9 and depth < 2:
            out.append(f"{p}for _ in 0..2 {{")
            inner = dict(live)
            body = []
            n = self.name()
            body.append(f"{p}    let {n} = D({self.id()});")
            inner_live = {n: "D"}
            self.block(depth + 1, inner_live, body, ind + 4)
            out.extend(body)
            out.append(f"{p}}}")
            _ = inner
        elif choice == 10 and ds:
            v = r.choice(ds)
            del live[v]
            c = self.name()
            out.append(f"{p}let {c} = move || {{")
            out.append(f"{p}    let _z = D({self.id()});")
            out.append(f"{p}    step();")
            out.append(f"{p}    {v}.0")
            out.append(f"{p}}};")
            if r.randrange(2):
                out.append(f"{p}{c}();")
            live[c] = "C"
        elif choice == 11:
            n = self.name()
            out.append(f"{p}let {n}: Box<dyn T> = Box::new(mk({self.id()}));")
            live[n] = "B"
        elif choice == 12:
            n = self.name()
            out.append(f"{p}let {n} = vec![D({self.id()}), mk({self.id()}), D({self.id()})];")
            live[n] = "V"
        elif choice == 13:
            # A temporary aggregate whose last part panics.
            out.append(f"{p}let _t = (D({self.id()}), mk({self.id()}), step());")
        elif choice == 14 and depth < 2:
            out.append(f"{p}{{")
            inner = {}
            self.block(depth + 1, inner, out, ind + 4)
            out.append(f"{p}}}")
        else:
            out.append(f"{p}step();")

    def program(self, funcs=3):
        out = [HEADER]
        for f in range(funcs):
            body = []
            self.block(0, {}, body, 4)
            body.append("    step();")
            out.append(f"fn f{f}() {{")
            out.extend(body)
            out.append("}")
            out.append("")
        out.append("fn main() {")
        out.append("    panic::set_hook(Box::new(|_| {}));")
        out.append("    for k in 0..40 {")
        for f in range(funcs):
            out.append("        STEP.store(0, Ordering::SeqCst);")
            out.append("        AT.store(k, Ordering::SeqCst);")
            out.append(f"        let r = panic::catch_unwind(|| f{f}());")
            out.append(f'        println!("f{f} k{{}} {{}}", k, r.is_err());')
        out.append("    }")
        out.append("}")
        return "\n".join(out) + "\n"


TOML = {
    "dev": '[profile.debug]\npanic = "unwind"\n',
    "rel": '[profile.release]\npanic = "unwind"\n',
    "relcl": '[profile.release]\npanic = "unwind"\nbackend = "cranelift"\n',
    "devllvm": '[profile.debug]\npanic = "unwind"\nbackend = "llvm"\n',
}


def run(cmd, cwd=None):
    try:
        p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True, timeout=120)
        return p.returncode, p.stdout, p.stderr
    except subprocess.TimeoutExpired:
        return -1, "", "timeout"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--shibac", required=True)
    ap.add_argument("--seeds", default="0-19")
    ap.add_argument("--work", default="/tmp/dropgen")
    ap.add_argument("--modes", default="dev,rel,relcl,devllvm")
    ap.add_argument("--keep", action="store_true")
    a = ap.parse_args()
    lo, _, hi = a.seeds.partition("-")
    seeds = range(int(lo), int(hi or lo) + 1)
    shibac = os.path.abspath(a.shibac)
    bad = 0
    for seed in seeds:
        d = os.path.join(a.work, f"s{seed}")
        shutil.rmtree(d, ignore_errors=True)
        os.makedirs(os.path.join(d, "pkg", "src"))
        src = Gen(seed).program()
        with open(os.path.join(d, "t.rs"), "w") as f:
            f.write(src)
        rc, _, err = run(["rustc", "--edition", "2021", "-A", "warnings", "-o", "oracle", "t.rs"], d)
        if rc != 0:
            print(f"seed {seed}: not valid Rust: {err.splitlines()[:3]}")
            bad += 1
            continue
        _, want, _ = run([os.path.join(d, "oracle")])
        shutil.copy(os.path.join(d, "t.rs"), os.path.join(d, "pkg", "src", "main.shiba"))
        failed = None
        for mode in a.modes.split(","):
            with open(os.path.join(d, "pkg", "shiba.toml"), "w") as f:
                f.write('[package]\nname = "p"\nversion = "0.1.0"\n\n' + TOML[mode])
            flag = ["--release"] if mode.startswith("rel") else []
            rc, got, err = run([shibac, "run", *flag, "--diag", "human"], os.path.join(d, "pkg"))
            if rc != 0 or got != want:
                w, g = want.splitlines(), got.splitlines()
                at = next((i for i in range(max(len(w), len(g))) if w[i:i + 1] != g[i:i + 1]), 0)
                failed = f"{mode} rc={rc} line {at}: want {w[at:at + 2]} got {g[at:at + 2]} {err.strip().splitlines()[-1:] if rc else ''}"
                break
        if failed:
            print(f"FAIL seed {seed} {failed} ({d})")
            bad += 1
        else:
            print(f"ok {seed}")
            if not a.keep:
                shutil.rmtree(d, ignore_errors=True)
    sys.exit(1 if bad else 0)


if __name__ == "__main__":
    main()
