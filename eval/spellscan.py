#!/usr/bin/env python3
"""Replay every shiba eval answer that once failed to parse against the current
shibac, and count the parse errors (E00xx) that remain: the Rust spellings
models write that shiba still rejects (candidates for SPEC §2.1 / W0006).

    python3 -I eval/spellscan.py [--shibac PATH] [--out DIR]
"""
import argparse, collections, glob, os, re, shutil, subprocess, sys, tempfile

PARSE = re.compile(r'"code":\s*"(E00\d\d)"[^}]*?"message":\s*"([^"]*)"', re.S)
FENCE = re.compile(r"```(?:shiba)?\n(.*?)```", re.S)


def main():
    here = os.path.dirname(os.path.abspath(__file__))
    ap = argparse.ArgumentParser()
    ap.add_argument("--shibac", default=os.path.join(here, "..", "target", "release", "shibac"))
    ap.add_argument("--out", default=os.path.join(here, "out"))
    args = ap.parse_args()
    shibac = os.path.abspath(args.shibac)
    counts, example, replayed = collections.Counter(), {}, 0
    with tempfile.TemporaryDirectory() as tmp:
        pkg = os.path.join(tmp, "p")
        for fb in sorted(glob.glob(os.path.join(args.out, "*", "attempts", "*.shiba.*.feedback.txt"))):
            if not PARSE.search(open(fb, errors="replace").read()):
                continue
            ans = fb[: -len(".feedback.txt")] + ".answer.txt"
            if not os.path.exists(ans):
                continue
            text = open(ans, errors="replace").read()
            blocks = FENCE.findall(text)
            shutil.rmtree(pkg, ignore_errors=True)
            os.makedirs(os.path.join(pkg, "src"))
            with open(os.path.join(pkg, "shiba.toml"), "w") as f:
                f.write('[package]\nname = "p"\nversion = "0.1.0"\n')
            with open(os.path.join(pkg, "src", "main.shiba"), "w") as f:
                f.write(blocks[-1] if blocks else text)
            replayed += 1
            try:
                p = subprocess.run([shibac, "--json", "check"], cwd=pkg, capture_output=True, text=True, timeout=60)
            except subprocess.TimeoutExpired:
                counts["(timeout)"] += 1
                continue
            hits = PARSE.findall(p.stdout + p.stderr)
            for code, msg in hits:
                key = f"{code} {msg}"
                counts[key] += 1
                example.setdefault(key, os.path.relpath(ans, args.out))
            if not hits:
                counts["(no parse error now)"] += 1
    print(f"answers replayed: {replayed}")
    for key, n in counts.most_common():
        print(f"{n:5} {key}" + (f"  | {example[key]}" if key in example else ""))
    return 0


if __name__ == "__main__":
    sys.exit(main())
