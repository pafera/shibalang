#!/usr/bin/env python3
"""Compare programs ported from Rust with their Rust originals.

  python3 -I bench/ports.py build <port> [--runs N]   release builds, clean and after an edit
  python3 -I bench/ports.py run <port> [--runs N]     what the built programs cost to run

Each port and its original are sibling checkouts of this repository (PORTS_DIR
names another parent). Both are built from `git archive HEAD` in target/ports/,
with shared caches and the daemon off. `build` keeps the programs for `run`.

Times are CPU seconds, user plus system, of a command and its children. Unlike
wall time they change little when the machine is busy.
"""
import json, os, re, resource, shutil, statistics, subprocess, sys, tempfile

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SIBLINGS = os.environ.get("PORTS_DIR", os.path.dirname(ROOT))
WORK = os.path.join(ROOT, "target", "ports")
SHIBAC = os.environ.get("SHIBAC", os.path.join(ROOT, "target", "release", "shibac"))

# `edit`: the file and function that gets a new `let`, the same one on each side.
PORTS = {
    "shibacode": {
        "rust": "shibacoderust",
        "cargo": ["--release", "-p", "shibacode-tui"],
        "bins": [("shibacode", "shibacode")],
        "edit": [("src/base/add_dir_hint.shiba", "add_dir_hint"),
                 ("shibacode-core/src/add_dir_hint.rs", "add_dir_hint")],
        "commands": [["--version"], ["--help"]],
    },
    "shibaterm": {
        "rust": "shibatermrust",
        "cargo": ["--release", "-p", "shibaterm", "--bin", "shibaterm-cli", "--bin", "shibaterm-mcp"],
        "bins": [("shibaterm-cli", "shibaterm-cli"), ("shibaterm-mcp", "shibaterm-mcp")],
        "edit": [("src/cli/mod.shiba", "doctor"), ("core/src/cli/mod.rs", "doctor")],
        "commands": [["--help"], ["ls", "--json"], ["search", "needle", "--json"],
                     ["doctor", "--json"], ["cost", "--since", "400d", "--json"]],
    },
    "shibafileserver": {
        "rust": "paferafileserver",
        "cargo": ["--release", "--bin", "paferafileserver"],
        "bins": [("shibafileserver", "paferafileserver")],
        "edit": [("src/features/listing.shiba", "getfolders"),
                 ("src/handlers/file_ops/listing.rs", "getfolders")],
        "commands": [["--version"], ["--help"]],
    },
    "shibafd": {
        "rust": "fd",
        "cargo": ["--release"],
        "bins": [("shibafd", "fd")],
        "edit": [("src/main.shiba", "main"), ("src/main.rs", "main")],
        "commands": [["--version"], ["--help"]],
    },
    # The profile of ripgrep's own releases.
    "shibaripgrep": {
        "rust": "ripgrep",
        "cargo": ["--profile", "release-lto"],
        "bins": [("shibaripgrep", "rg")],
        "edit": [("src/main.shiba", "main"), ("crates/core/main.rs", "main")],
        "commands": [["--version"], ["--help"]],
    },
}


def measure(command, cwd, env):
    """CPU seconds and peak RSS in MiB of the largest process."""
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    with tempfile.TemporaryFile() as log, tempfile.NamedTemporaryFile() as rss:
        code = subprocess.run(["/usr/bin/time", "-l", "-o", rss.name] + command, cwd=cwd, env=env,
                              stdin=subprocess.DEVNULL, stdout=log, stderr=log).returncode
        if code:
            log.seek(0)
            sys.exit("{} failed:\n{}".format(" ".join(command), log.read()[-3000:].decode("utf-8", "replace")))
        peak = int(re.search(rb"(\d+)\s+maximum resident", open(rss.name, "rb").read()).group(1))
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    return after.ru_utime + after.ru_stime - before.ru_utime - before.ru_stime, peak / (1 << 20)


def export(repo, dest):
    """The files of `repo` at HEAD."""
    shutil.rmtree(dest, ignore_errors=True)
    os.makedirs(dest)
    archive = subprocess.Popen(["git", "-C", repo, "archive", "HEAD"], stdout=subprocess.PIPE)
    subprocess.run(["tar", "-x", "-C", dest], stdin=archive.stdout, check=True)
    if archive.wait():
        sys.exit("git archive failed in " + repo)
    return subprocess.check_output(["git", "-C", repo, "rev-parse", "--short", "HEAD"], text=True).strip()


def edit(path, function, number, end):
    lines = open(path).read().split("\n")
    lines = [line for line in lines if "bench_edit" not in line]
    at = next(i for i, line in enumerate(lines) if re.search(r"\bfn " + function + r"\(", line))
    while not lines[at].rstrip().endswith("{"):
        at += 1
    lines.insert(at + 1, "    let _bench_edit = {}{}".format(number, end))
    open(path, "w").write("\n".join(lines))


def build(name, runs):
    port = PORTS[name]
    shiba, rust = os.path.join(WORK, name), os.path.join(WORK, port["rust"])
    commits = [export(os.path.join(SIBLINGS, name), shiba), export(os.path.join(SIBLINGS, port["rust"]), rust)]
    manifest = os.path.join(rust, "Cargo.toml")
    if "[workspace]" not in open(manifest).read():
        with open(manifest, "a") as out:
            out.write("\n[workspace]\n")  # or cargo joins a workspace further up
    link = os.path.join(WORK, "shibalang")
    if not os.path.islink(link):
        os.symlink(ROOT, link)
    base = {k: v for k, v in os.environ.items() if not k.startswith(("SHIBA_", "CARGO", "RUST"))}
    sides = [
        ("shiba", shiba, [SHIBAC, "build", "--release"], os.path.join(shiba, "target"), "",
         dict(base, SHIBA_DAEMON="0", SHIBA_SHARED_CACHE="", SHIBA_C_CACHE="0", SHIBA_IGNORE_PIN="1")),
        ("rust", rust, ["cargo", "build", "--offline"] + port["cargo"], os.path.join(rust, "target"), ";",
         dict(base, RUSTC_WRAPPER="", CARGO_TARGET_DIR=os.path.join(rust, "target"))),
    ]
    result = {"port": name, "shibac": subprocess.check_output([SHIBAC, "--version"], text=True).split("\n")[0],
              "rustc": subprocess.check_output(["rustc", "--version"], cwd=rust, env=base, text=True).strip(),
              "commits": commits}
    for index, (side, cwd, command, target, end, env) in enumerate(sides):
        rows = {"clean": [], "first edit": [], "later edit": []}
        for run in range(runs):
            shutil.rmtree(target, ignore_errors=True)
            rows["clean"].append(measure(command, cwd, env))
        path, function = port["edit"][index]
        for number in range(runs + 1):
            edit(os.path.join(cwd, path), function, number, end)
            rows["later edit" if number else "first edit"].append(measure(command, cwd, env))
        out = os.path.join(target, "shiba", "release") if side == "shiba" else os.path.join(target, "release-lto" if "release-lto" in port["cargo"] else "release")
        keep = os.path.join(WORK, "bin", name, side)
        shutil.rmtree(keep, ignore_errors=True)
        os.makedirs(keep)
        sizes = {}
        for pair in port["bins"]:
            shutil.copy(os.path.join(out, pair[index]), os.path.join(keep, pair[0]))
            subprocess.run(["strip", os.path.join(keep, pair[0])], stderr=subprocess.DEVNULL)
            sizes[pair[0]] = os.path.getsize(os.path.join(keep, pair[0]))
        result[side] = {"builds": rows, "bytes": sizes}
    json.dump(result, open(os.path.join(WORK, name + ".json"), "w"), indent=1)
    print(result["shibac"], "|", result["rustc"], "|", *commits)
    print("| {} | shiba CPU s | Rust CPU s | shiba peak MiB | Rust peak MiB |\n|---|---:|---:|---:|---:|".format(name))
    for row in ("clean", "first edit", "later edit"):
        cells = [" / ".join("{:.{}f}".format(run[part], digits) for run in result[side]["builds"][row])
                 for part, digits in ((0, 1), (1, 0)) for side in ("shiba", "rust")]
        print("| {} | {} |".format(row, " | ".join(cells)))
    for program, size in result["shiba"]["bytes"].items():
        print("{}: {:.1f} MB, Rust {:.1f} MB".format(program, size / 1e6, result["rust"]["bytes"][program] / 1e6))


def run(name, runs):
    """Median CPU milliseconds of each command, the two programs taking turns."""
    port = PORTS[name]
    program = port["bins"][0][0]
    print("| {} | shiba CPU ms | Rust CPU ms | shiba peak MiB | Rust peak MiB |\n|---|---:|---:|---:|---:|".format(program))
    with tempfile.TemporaryDirectory() as home:
        data = os.path.join(home, "data")
        os.makedirs(os.path.join(data, "transcripts"))
        tests = os.path.join(WORK, name, "tests", "data")
        if name == "shibaterm":
            shutil.copy(os.path.join(tests, "db", "sessions.db"), data)
            for file in ("1.txt.gz", "2.txt.gz", "3.txt.gz", "index.db"):
                shutil.copy(os.path.join(tests, "transcripts", file), os.path.join(data, "transcripts"))
        env = {"PATH": "/usr/bin:/bin", "HOME": home, "TZ": "UTC", "LANG": "C", "SHELL": "/bin/zsh",
               "SHIBATERM_DATA_DIR": data}
        for command in port["commands"]:
            seen = {"shiba": [], "rust": []}
            for _ in range(runs):
                for side in seen:
                    seen[side].append(measure([os.path.join(WORK, "bin", name, side, program)] + command, home, env))
            cells = ["{:.{}f}".format(statistics.median(r[part] for r in seen[side]) * scale, 1)
                     for part, scale in ((0, 1000), (1, 1)) for side in ("shiba", "rust")]
            print("| `{}` | {} |".format(" ".join(command), " | ".join(cells)))


def main():
    args = sys.argv[1:]
    if len(args) < 2 or args[0] not in ("build", "run") or args[1] not in PORTS:
        sys.exit(__doc__)
    runs = int(args[args.index("--runs") + 1]) if "--runs" in args else (2 if args[0] == "build" else 40)
    (build if args[0] == "build" else run)(args[1], runs)


if __name__ == "__main__":
    main()
