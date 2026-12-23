#!/usr/bin/env python3
"""Compare the ports of fd and ripgrep with the originals on the same files.

  python3 -I bench/search.py fd <shiba program> <fd> [--runs N]
  python3 -I bench/search.py rg <shiba program> <rg> [--runs N]

fd walks a made tree of 200,000 files, where every tenth folder has a .gitignore.
ripgrep searches two copies of this repository's files, and one file of 200 MB.
Both programs must print the same lines, in any order, or the script stops.
"""
import os, shlex, shutil, statistics, subprocess, sys, tempfile, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WORK = os.path.join(ROOT, "target", "search")

FD = [["."], ["-H", "-I", "."], [r"f[0-4]\.txt$"], ["-e", "txt", "f7"], ["-j1", "."]]
RG = [["fn main"], ["zzzznotpresent"], ["fn [a-z_]+"], ["[a-z]+::[A-Za-z_]+"], ["-i", "ERROR"],
      ["-c", "fn "], ["-l", "unsafe"], ["-j1", "fn "]]


def make_tree(top):
    """20,000 folders, ten in each, with ten files in each; a twentieth are hidden."""
    folders = [top]
    for number in range(20000):
        folder = folders[number]
        os.makedirs(folder, exist_ok=True)
        for i in range(10):
            hidden = "." if (number * 10 + i) % 20 == 0 else ""
            open(os.path.join(folder, "{}f{}.txt".format(hidden, i)), "w").close()
        if number % 10 == 9:
            with open(os.path.join(folder, ".gitignore"), "w") as rules:
                rules.write("/f3.txt\n*.log\n!keep.log\nf8.*\n**/made-{}\n".format(number))
        if len(folders) < 20000:
            folders += [os.path.join(folder, "d{}".format(i)) for i in range(10)]
    os.makedirs(os.path.join(top, ".git"))


def make_corpus(top):
    for copy in range(2):
        folder = os.path.join(top, "copy{}".format(copy))
        os.makedirs(folder)
        archive = subprocess.Popen(["git", "-C", ROOT, "archive", "HEAD"], stdout=subprocess.PIPE)
        subprocess.run(["tar", "-x", "-C", folder], stdin=archive.stdout, check=True)
        if archive.wait():
            sys.exit("git archive failed")


def make_big(path):
    listing = subprocess.check_output(["git", "-C", ROOT, "ls-files", "crates/*.rs"], text=True).split("\n")
    text = b"".join(open(os.path.join(ROOT, name), "rb").read() for name in listing if name)
    with open(path, "wb") as out:
        while out.tell() < 200e6:
            out.write(text)


def once(command, cwd, out):
    """Wall and CPU seconds and peak MiB (macOS counts bytes, Linux KiB)."""
    out.seek(0)
    out.truncate()
    start = time.perf_counter()
    child = subprocess.Popen(command, cwd=cwd, stdin=subprocess.DEVNULL, stdout=out)
    _, status, used = os.wait4(child.pid, 0)
    wall = time.perf_counter() - start
    child.returncode = os.waitstatus_to_exitcode(status)
    if child.returncode not in (0, 1):
        sys.exit("{} failed with {}".format(" ".join(command), child.returncode))
    return wall, used.ru_utime + used.ru_stime, used.ru_maxrss / (1 << (20 if sys.platform == "darwin" else 10))


def compare(label, commands, cwd, runs):
    seen = [[], []]
    with tempfile.TemporaryFile() as out:
        lines = []
        for command in commands:
            once(command, cwd, out)
            out.seek(0)
            lines.append(sorted(out.read().split(b"\n")))
        if lines[0] != lines[1]:
            extra = set(lines[0]) ^ set(lines[1])
            sys.exit("{}: the output differs in {} lines, such as {}".format(label, len(extra), sorted(extra)[:3]))
        for number in range(runs):
            for side in ((0, 1), (1, 0))[number % 2]:
                seen[side].append(once(commands[side], cwd, out))
    middle = [[statistics.median(run[part] for run in side) for side in seen] for part in range(3)]
    print("| `{}` | {:,} | {:.0f} | {:.0f} | {:.0f} | {:.0f} | {:.0f} | {:.0f} |".format(
        label, len(lines[0]) - 1, *(1000 * v for v in middle[1] + middle[0]), *middle[2]), flush=True)


def main():
    args = sys.argv[1:]
    runs = 15
    if "--runs" in args:
        at = args.index("--runs")
        runs = int(args[at + 1])
        del args[at:at + 2]
    if len(args) != 3 or args[0] not in ("fd", "rg"):
        sys.exit(__doc__)
    tool, programs = args[0], [os.path.abspath(p) for p in args[1:]]
    data = os.path.join(WORK, tool)
    if not os.path.exists(data):
        shutil.rmtree(data + ".new", ignore_errors=True)
        os.makedirs(data + ".new")
        if tool == "fd":
            make_tree(data + ".new")
        else:
            make_corpus(os.path.join(data + ".new", "tree"))
            make_big(os.path.join(data + ".new", "big.txt"))
        os.rename(data + ".new", data)
    print("| Command | lines | shiba CPU ms | Rust CPU ms | shiba wall ms | Rust wall ms | shiba MiB | Rust MiB |")
    print("|---|---:|---:|---:|---:|---:|---:|---:|")
    if tool == "fd":
        for command in FD:
            compare("fd " + shlex.join(command), [[p] + command for p in programs], data, runs)
        return
    for command in RG:
        compare("rg " + shlex.join(command) + " tree", [[p] + command + ["tree"] for p in programs], data, runs)
    for pattern in ("zzzznotpresent", "fn main", "[0-9]+"):
        compare("rg " + shlex.join([pattern, "big.txt"]), [[p, pattern, "big.txt"] for p in programs], data, runs)


if __name__ == "__main__":
    main()
