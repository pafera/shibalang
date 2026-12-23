"""Write the licences of everything linked into `shibac` to one file.

usage: third-party.py <out file>

Reads the crates `shibac` depends on from `cargo metadata`, and the licence
files each one ships. The Rust standard library's notices come from the
toolchain.
"""
import html
import json
import pathlib
import re
import subprocess
import sys

NAMES = re.compile(r"^(licen[cs]e|copying|notice|copyright|unlicense|patents)", re.I)


def run(*args):
    return subprocess.run(args, check=True, capture_output=True, text=True).stdout


def linked_crates():
    """Every crate reachable from `shibac` without dev-dependencies."""
    host = re.search(r"^host: (.*)$", run("rustc", "-vV"), re.M).group(1)
    meta = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                          "--filter-platform", host))
    packages = {p["id"]: p for p in meta["packages"]}
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    todo = [i for i, p in packages.items() if p["name"] == "shibac"]
    seen = set()
    while todo:
        at = todo.pop()
        if at in seen:
            continue
        seen.add(at)
        for dep in nodes[at]["deps"]:
            if any(kind["kind"] != "dev" for kind in dep["dep_kinds"]):
                todo.append(dep["pkg"])
    crates = [packages[i] for i in seen if packages[i]["source"]]
    return sorted(crates, key=lambda p: (p["name"], p["version"]))


def main():
    texts = {}
    out = ["Licences of the third-party code linked into shibac.\n"]
    for crate in linked_crates():
        name = f"{crate['name']} {crate['version']}"
        out.append(f"{name}\n  licence: {crate['license'] or 'see its licence file'}\n"
                   f"  authors: {', '.join(crate['authors']) or 'not listed'}\n"
                   f"  source:  {crate['repository'] or 'https://crates.io/crates/' + crate['name']}\n")
        folder = pathlib.Path(crate["manifest_path"]).parent
        files = [f for f in sorted(folder.iterdir()) if f.is_file() and NAMES.match(f.name)]
        if not files:
            out.append("  (the crate ships no licence file; the licence named above applies)\n")
        for file in files:
            text = file.read_text(encoding="utf-8", errors="replace").strip()
            texts.setdefault(text, []).append(f"{name}: {file.name}")

    docs = pathlib.Path(run("rustc", "--print", "sysroot").strip()) / "share/doc/rust"
    library = (docs / "COPYRIGHT-library.html").read_text(encoding="utf-8")
    library = re.sub(r"<(style|script).*?</\1>", "", library, flags=re.S)
    library = html.unescape(re.sub(r"<[^>]+>", "", library))
    texts[re.sub(r"\n\s*\n+", "\n\n", library).strip()] = ["The Rust standard library"]

    for text, users in texts.items():
        out.append("=" * 78 + "\n" + "\n".join(users) + "\n" + "=" * 78 + "\n\n" + text + "\n")
    pathlib.Path(sys.argv[1]).write_text("\n".join(out), encoding="utf-8")


if __name__ == "__main__":
    main()
