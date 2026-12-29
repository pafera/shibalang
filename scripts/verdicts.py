#!/usr/bin/env python3
"""Compare the verdicts of two compilers on small programs.

    python3 scripts/verdicts.py BASE_SHIBAC NEW_SHIBAC [DIR...] [--rustc] [--jobs N] [--write]

A program is one `.shiba` file with a `main`. Its header:

    //! rust: ok | E0597 [, E0499] | error     rustc's verdict (`error`: no code)
    //! known: accepted | refused: reason      a known difference from Rust

Exit 1: a new acceptance that must be refused, a new refusal that must be
accepted, or a crash or timeout of the new compiler. With `--rustc`, also a
wrong header.
"""
import argparse, concurrent.futures, hashlib, json, os, re, signal, subprocess, sys
import tempfile, time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TIMEOUT = 20
MAX_KB = 4 * 1024 * 1024
RUST = re.compile(r"^//! rust:[ \t]*(.*?)[ \t]*$", re.M)
KNOWN = re.compile(r"^//! known:[ \t]*(accepted|refused)\b", re.M)


def resident_kb(pid):
    try:
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)],
                             capture_output=True, text=True, timeout=5).stdout
        return int(out.strip() or 0)
    except (OSError, ValueError, subprocess.TimeoutExpired):
        return 0


def limited(command, env, timeout):
    """Run within the time and memory limits: (exit code or None, output, why)."""
    with tempfile.TemporaryFile() as out:
        p = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=out, stderr=out,
                             env=env, start_new_session=True)
        end, why = time.monotonic() + timeout, ""
        try:
            while not why:
                try:
                    p.wait(0.25)
                    break
                except subprocess.TimeoutExpired:
                    if time.monotonic() > end:
                        why = "timeout"
                    elif resident_kb(p.pid) > MAX_KB:
                        why = "out of memory"
        finally:
            if p.poll() is None:
                if hasattr(os, "killpg"):
                    os.killpg(p.pid, signal.SIGKILL)
                else:
                    p.kill()
                p.wait()
        out.seek(0)
        return (None if why else p.returncode), out.read().decode(errors="replace"), why


def diagnostics(output):
    for line in output.splitlines():
        if line.startswith("{"):
            try:
                yield json.loads(line)
            except ValueError:
                pass


def check(shibac, program, env):
    """`accepted`, `refused E...`, `timeout`, `out of memory` or `crash ...`."""
    code, output, why = limited(
        [shibac, "check", "--error-limit", "0", "--diag", "json", str(program)], env, TIMEOUT)
    if why:
        return why
    codes = sorted({d.get("code") or "error" for d in diagnostics(output)
                    if d.get("severity") == "error"})
    if code == 0:
        return "accepted"
    if code == 1 and codes:
        return "refused " + " ".join(codes)
    return f"crash (exit {code})"


def rustc(program, work):
    """rustc's verdict, as written after `rust:`, and why it gave none."""
    with tempfile.TemporaryDirectory(dir=work) as out:
        code, output, why = limited(
            ["rustc", "--edition", "2024", "--emit=metadata", "--crate-name", "p",
             "--error-format=json", "--out-dir", out, str(program)], os.environ, 60)
    if code == 0:
        return "ok", ""
    errors = [d for d in diagnostics(output) if d.get("level") == "error"]
    if why or code != 1 or not errors:
        return None, why or f"exit {code}"
    codes = sorted({d["code"]["code"] for d in errors if d.get("code")})
    return ", ".join(codes) or "error", ""


def compiler_hash(shibac):
    """Of the binary and the std it reads (beside it, or two folders up)."""
    exe = Path(shibac).resolve()
    h = hashlib.sha256(exe.read_bytes())
    for std in (exe.parent / "std", exe.parent / ".." / ".." / "std"):
        if std.is_dir():
            for f in sorted([std / "shiba.toml", *(std / "src").rglob("*")]):
                if f.is_file():
                    h.update(f.relative_to(std).as_posix().encode() + b"\0" + f.read_bytes())
            break
    return h.hexdigest()


def cache_dir():
    # Not in the shared temporary folder, where another user could plant verdicts.
    root = os.environ.get("XDG_CACHE_HOME") or os.environ.get("LOCALAPPDATA")
    path = (Path(root) if root else Path.home() / ".cache") / "shibac-verdicts"
    path.mkdir(mode=0o700, parents=True, exist_ok=True)
    return path


def cached_check(shibac, key, program, env, cache):
    entry = cache / hashlib.sha256(key.encode() + program.read_bytes()).hexdigest()
    try:
        return entry.read_text(), True
    except OSError:
        pass
    verdict = check(shibac, program, env)
    if verdict.startswith(("accepted", "refused")):
        fd, part = tempfile.mkstemp(dir=cache)
        with os.fdopen(fd, "w") as out:
            out.write(verdict)
        os.replace(part, entry)
    return verdict, False


def write_header(program, verdict):
    text = program.read_text()
    line = f"//! rust: {verdict}"
    text = RUST.sub(line, text, 1) if RUST.search(text) else f"{line}\n{text}"
    program.write_text(text)


def section(title, rows):
    if rows:
        print(f"\n{title} ({len(rows)}):")
        for row in rows:
            print("  " + row)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("base")
    ap.add_argument("new")
    ap.add_argument("dirs", nargs="*", default=[str(ROOT / "tests" / "verdicts")])
    ap.add_argument("--rustc", action="store_true", help="check the `rust:` headers")
    ap.add_argument("--write", action="store_true", help="correct them (with --rustc)")
    ap.add_argument("--jobs", type=int, default=max(1, (os.cpu_count() or 2) // 2))
    args = ap.parse_args()
    if args.write and not args.rustc:
        ap.error("--write needs --rustc")
    base, new = (os.path.abspath(s) for s in (args.base, args.new))
    for s in (base, new):
        if not os.access(s, os.X_OK):
            ap.error(f"not a program: {s}")
    programs = sorted({f.resolve() for d in args.dirs for f in Path(d).rglob("*.shiba")
                       if "target" not in f.relative_to(d).parts})
    if not programs:
        ap.error("no `.shiba` files")
    names = {p: os.path.relpath(p) for p in programs}

    with tempfile.TemporaryDirectory() as work, \
            concurrent.futures.ThreadPoolExecutor(max(1, args.jobs)) as pool:
        env = dict(os.environ, SHIBA_DAEMON="0", SHIBA_HOME=work, SHIBA_SHARED_CACHE="")
        times, wrong, silent, rust = {}, [], [], {}
        for p in programs:
            found = RUST.search(p.read_text())
            rust[p] = found[1] if found else None

        if args.rustc:
            start = time.monotonic()
            for p, (verdict, why) in zip(programs, pool.map(lambda p: rustc(p, work), programs)):
                if verdict is None:
                    silent.append(f"{names[p]}: {why}")
                elif rust[p] != verdict:
                    wrong.append(f"{names[p]}: header {rust[p]}, rustc {verdict}")
                    rust[p] = verdict
                    if args.write:
                        write_header(p, verdict)
            times["rustc"] = time.monotonic() - start

        start = time.monotonic()
        key, cache = compiler_hash(base), cache_dir()
        results = list(pool.map(lambda p: cached_check(base, key, p, env, cache), programs))
        old = {p: r[0] for p, r in zip(programs, results)}
        hits = sum(r[1] for r in results)
        times["base"] = time.monotonic() - start
        start = time.monotonic()
        now = dict(zip(programs, pool.map(lambda p: check(new, p, env), programs)))
        times["new"] = time.monotonic() - start

    known = {p: (KNOWN.search(p.read_text()) or [None, None])[1] for p in programs}
    broken = lambda v: not v.startswith(("accepted", "refused"))
    must_refuse = lambda p: rust[p] not in (None, "ok") and known[p] != "accepted"
    must_accept = lambda p: rust[p] == "ok" and known[p] != "refused"
    row = lambda p: f"{names[p]}: {old[p]} -> {now[p]} (rust: {rust[p]})"

    accepted = [p for p in programs if old[p].startswith("refused") and now[p] == "accepted"]
    refused = [p for p in programs if old[p] == "accepted" and now[p].startswith("refused")]
    changed = [p for p in programs if old[p].startswith("refused")
               and now[p].startswith("refused") and old[p] != now[p]]
    failed = [p for p in programs if broken(now[p])]
    bad = [p for p in accepted if must_refuse(p)] + [p for p in refused if must_accept(p)]
    holes = lambda got: [p for p in programs
                         if got[p] == "accepted" and rust[p] not in (None, "ok") and not known[p]]
    strict = lambda got: [p for p in programs
                          if got[p].startswith("refused") and rust[p] == "ok" and not known[p]]

    section("wrong headers" + (", corrected" if args.write else ""), wrong)
    section("no verdict of rustc, header kept", silent)
    section("newly accepted", [row(p) for p in accepted])
    section("newly refused", [row(p) for p in refused])
    section("error codes changed", [row(p) for p in changed])
    section("crash or timeout, new", [row(p) for p in failed])
    section("crash or timeout, base only",
            [row(p) for p in programs if broken(old[p]) and not broken(now[p])])
    section("holes in new (rustc refuses, accepted)",
            [f"{names[p]} (rust: {rust[p]})" for p in holes(now)])
    section("valid but refused by new", [f"{names[p]}: {now[p]}" for p in strict(now)])
    section("FAIL", [row(p) for p in bad + failed])

    print(f"\n{len(programs)} programs: {len(accepted)} newly accepted, {len(refused)} newly "
          f"refused, {len(changed)} codes changed, {len(failed)} crash or timeout")
    print(f"holes: base {len(holes(old))}, new {len(holes(now))}; "
          f"valid but refused: base {len(strict(old))}, new {len(strict(now))}")
    print("time: " + ", ".join(f"{k} {v:.1f} s" for k, v in times.items())
          + f" ({hits} base results cached)")
    sys.exit(1 if bad or failed or (wrong and not args.write) else 0)


if __name__ == "__main__":
    main()
