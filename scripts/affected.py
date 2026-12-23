#!/usr/bin/env python3
"""Map changed files to a nextest filterset (`ci.sh affected`).

Reads paths (one per line) on stdin; prints ALL, NONE, or a filterset.
Unknown paths select ALL (fail safe).
"""
import json, os, re, subprocess, sys

# Fixture loops a crate's change cannot reach.
UI = "test(/^ui::/) | test(/^fix_property::/)"

# Per crate: loops it needs not run. Others run rdeps(crate) in full.
CRATE_SKIP = {
    "shiba_codegen": UI,
    "shiba_codegen_llvm": UI,
    "shiba_link": UI,
}
# Crates whose change selects everything.
CRATE_ALL = {"shiba_driver"}

CHECK_LOOPS = "test(/^check_implies_build::/) | test(/^fz_mutation::/)"
# The path table: first match wins. Value: ALL, NONE or a filterset.
PATHS = [
    (r"tests/ui/", f"test(/^ui::/) | test(/^fix_property::/) | test(/^coverage::/) | {CHECK_LOOPS}"),
    (r"tests/run/", f"test(/^run::/) | test(/^fix_property::/) | {CHECK_LOOPS}"),
    (r"tests/fmt/", "rdeps(shiba_fmt)"),
    (r"tests/pkg/", "test(/^packages::/)"),
    (r"packages/([^/]+)/", lambda m: f"test(/^packages::canonical_and_green::{m[1]}$/)"),
    (r"SPEC\.md$|docs/spec/", "test(/^sc_spec_examples::/)"),
    (r"tests/probes/", "NONE"),
    (r"\.github/", "test(/^workflow::/)"),
    (r"[^/]+\.md$|docs/|\.playwright-mcp/", "NONE"),
]


def crates():
    out = subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--no-deps"])
    root = json.loads(out)["workspace_root"] + "/"
    return {
        p["manifest_path"][len(root):].rsplit("/", 1)[0]: p["name"]
        for p in json.loads(out)["packages"]
    }


def select(files):
    by_dir = crates()
    parts = []
    for f in files:
        sel = None
        m = re.match(r"(crates/[^/]+)/", f)
        if m:
            name = by_dir.get(m[1])
            if name is None or name in CRATE_ALL:
                return "ALL"
            skip = CRATE_SKIP.get(name)
            sel = f"rdeps({name})" + (f" & not ({skip})" if skip else "")
        else:
            for pat, val in PATHS:
                m = re.match(pat, f) or re.search(r"^" + pat, f)
                if m:
                    sel = val(m) if callable(val) else val
                    break
        if sel is None or sel == "ALL":
            return "ALL"
        if sel != "NONE" and sel not in parts:
            parts.append(sel)
    return " | ".join(f"({p})" for p in parts) if parts else "NONE"


def wasm_fixtures(files):
    """Stems of new or changed run fixtures that still exist."""
    stems = []
    for f in files:
        m = re.fullmatch(r"tests/run/([^/]+)\.shiba", f)
        if m and os.path.exists(f):
            stems.append(m[1])
    return ",".join(sorted(set(stems)))


if __name__ == "__main__":
    files = [l.strip() for l in sys.stdin if l.strip()]
    if sys.argv[1:2] == ["--wasm"]:
        print(wasm_fixtures(files))
        sys.exit(0)
    print(select(files))
