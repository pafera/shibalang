#!/usr/bin/env python3
"""Pack the public toml-test corpus into tests/data/toml-test.jsonl.

usage: gen-toml-test.py <toml-test tests dir> [probe binary]

<tests dir> holds valid/ (x.toml + x.json, toml-test's tagged JSON) and invalid/
(x.toml). With a probe (`probe parse <file>` printing `ERR ...` on a rejected
document) each line also records whether toml 1.1.4 accepts it ("real"), so
cases that changed between TOML 1.0 and 1.1 can be told apart.
"""
import json, os, subprocess, sys

root = sys.argv[1]
probe = sys.argv[2] if len(sys.argv) > 2 else None
out = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "tests", "data", "toml-test.jsonl")

def real(path):
    if not probe:
        return None
    r = subprocess.run([probe, "parse", path], capture_output=True, text=True)
    return not r.stdout.startswith("ERR")

lines = []
for kind in ("valid", "invalid"):
    for dirpath, _, files in sorted(os.walk(os.path.join(root, kind))):
        for f in sorted(files):
            if not f.endswith(".toml"):
                continue
            p = os.path.join(dirpath, f)
            raw = open(p, "rb").read()
            try:
                text = raw.decode("utf-8")
            except UnicodeDecodeError:
                continue  # not valid UTF-8: a Rust `&str` cannot hold it
            case = {"name": os.path.relpath(p, root)[:-5], "ok": kind == "valid", "toml": text}
            if kind == "valid":
                case["json"] = json.load(open(p[:-5] + ".json"))
            r = real(p)
            if r is not None:
                case["real"] = r
            lines.append(json.dumps(case, ensure_ascii=False, sort_keys=True))
open(out, "w").write("\n".join(lines) + "\n")
print(len(lines), "cases")
