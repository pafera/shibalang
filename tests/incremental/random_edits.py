#!/usr/bin/env python3
"""Seeded random edits under SHIBA_MONO_VERIFY=1.

    python3 tests/incremental/random_edits.py <shibac> <package> [--seed S] [--edits N] [--keep]

Copies <package> to a temporary directory, builds it, then applies N edits
one after another (a comment line before a random function, or a `let` at the
top of its body) and builds after each with SHIBA_MONO_VERIFY=1, which fails
the build when the partial mono differs from the whole one. Exits 1 on the
first failing build, printing the seed, the edit and the output.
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

FN = re.compile(r"^(\s*)(pub(\([a-z]+\))?\s+)?(unsafe\s+)?fn\s+[A-Za-z_]\w*")


def functions(root):
    """(path, fn line, body line) for each function with a body."""
    found = []
    for dirpath, dirs, files in os.walk(root):
        dirs[:] = sorted(d for d in dirs if d != "target")
        for name in sorted(files):
            if not name.endswith(".shiba"):
                continue
            path = os.path.join(dirpath, name)
            with open(path) as f:
                lines = f.read().split("\n")
            for i, line in enumerate(lines):
                if not FN.match(line):
                    continue
                # The body opens on the line ending the signature with `{`; a
                # signature that ends otherwise (a trait method) has none.
                depth = 0
                for j in range(i, min(i + 30, len(lines))):
                    s = lines[j].split("//")[0].rstrip()
                    depth += s.count("(") + s.count("[") - s.count(")") - s.count("]")
                    if s.endswith("{"):
                        found.append((path, i, j))
                        break
                    nxt = lines[j + 1].strip() if j + 1 < len(lines) else ""
                    if depth <= 0 and not s.endswith(",") and not nxt.startswith(("->", "where", "{")) and not s.strip().startswith("where"):
                        break
    return found


def edit(path, line, text):
    with open(path) as f:
        lines = f.read().split("\n")
    lines.insert(line, text)
    with open(path, "w") as f:
        f.write("\n".join(lines))


def build(shibac, pkg):
    env = dict(os.environ, SHIBA_MONO_VERIFY="1", SHIBA_DAEMON="0")
    return subprocess.run(
        [shibac, "build"], cwd=pkg, env=env, capture_output=True, text=True
    )


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("shibac")
    ap.add_argument("package")
    ap.add_argument("--seed", type=int, default=1)
    ap.add_argument("--edits", type=int, default=40)
    ap.add_argument("--keep", action="store_true")
    ap.add_argument("--only", help="edit only paths containing this")
    a = ap.parse_args()
    shibac = os.path.abspath(a.shibac)
    src = os.path.abspath(a.package)
    work = tempfile.mkdtemp()
    # Beside the original's parent, so `../` path dependencies still resolve.
    pkg = os.path.join(work, os.path.basename(src))
    shutil.copytree(src, pkg, ignore=shutil.ignore_patterns("target"))
    for entry in os.listdir(os.path.dirname(src)):
        if entry != os.path.basename(src):
            os.symlink(os.path.join(os.path.dirname(src), entry), os.path.join(work, entry))
    rng = random.Random(a.seed)
    start = time.time()
    status = 0
    try:
        r = build(shibac, pkg)
        if r.returncode != 0:
            print(r.stdout + r.stderr)
            print("random_edits: the unedited package does not build", file=sys.stderr)
            status = 1
            return status
        n = 0
        for n in range(1, a.edits + 1):
            fns = [f for f in functions(pkg) if not a.only or a.only in f[0]]
            path, fn_line, body_line = rng.choice(fns)
            with open(path) as f:
                indent = FN.match(f.read().split("\n")[fn_line]).group(1)
            if rng.random() < 0.5:
                at, text, what = fn_line, f"{indent}// edit {n}", "comment"
            else:
                at, text, what = body_line + 1, f"{indent}    let _edit{n} = {n}", "let"
            edit(path, at, text)
            where = f"{os.path.relpath(path, pkg)}:{fn_line + 1}"
            r = build(shibac, pkg)
            if r.returncode != 0:
                print(r.stdout + r.stderr)
                print(f"FAIL seed={a.seed} edit={n} {what} {where}", file=sys.stderr)
                status = 1
                break
            print(f"ok {n} {what} {where}", flush=True)
        print(f"random_edits: seed {a.seed}, {n} edits, {time.time() - start:.1f} s, {'FAIL' if status else 'pass'}")
        return status
    finally:
        if a.keep or status:
            print(f"random_edits: kept {pkg}")
        else:
            shutil.rmtree(work)


if __name__ == "__main__":
    sys.exit(main())
