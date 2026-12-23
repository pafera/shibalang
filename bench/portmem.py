#!/usr/bin/env python3
"""Peak memory of a clean build of the shibacode port.

  python3 -I bench/portmem.py <shibac> [--debug] [--runs N] [KEY=VAL ...]

Copies ../shibacode (no target/, .git/, dist/) into
target/scratch/portmem/, links this checkout as its `../shibalang`, and runs
a clean `build` there with every cache off. Prints, per run, CPU s
(user+sys), peak RSS (ps every 0.1 s and rusage), and with SHIBA_TIMINGS=1
the RSS when each phase line printed. Kills the build at 30 GiB.
"""
import os, resource, shutil, subprocess, sys, threading, time

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
PORT = os.path.join(os.path.dirname(ROOT), "shibacode")
LIMIT_KB = 30 * 2**20

args = sys.argv[1:]
if not args:
    sys.exit(__doc__)
shibac, args = os.path.abspath(args[0]), args[1:]
debug = "--debug" in args
runs = 1
if "--runs" in args:
    runs = int(args[args.index("--runs") + 1])
env = dict(os.environ, SHIBA_DAEMON="0", SHIBA_SHARED_CACHE="", SHIBA_C_CACHE="0",
           SHIBA_PROGRESS="never", SHIBA_IGNORE_PIN="1")
for kv in args:
    if "=" in kv:
        k, v = kv.split("=", 1)
        env[k] = v

scratch = os.path.join(ROOT, "target", "scratch", "portmem")
port = os.path.join(scratch, "shibacode")
os.makedirs(scratch, exist_ok=True)
subprocess.run(["rsync", "-a", "--delete", "--exclude", "target", "--exclude", ".git",
                "--exclude", "dist", "--exclude", "*.webp", "--exclude", "*.png", "--exclude", "*.jpg",
                PORT + "/", port + "/"], check=True)
link = os.path.join(scratch, "shibalang")
if os.path.islink(link):
    os.remove(link)
os.symlink(ROOT, link)
print(subprocess.run([shibac, "--version"], capture_output=True, text=True).stdout.strip())
print("load:", os.getloadavg()[0])

for run in range(1, runs + 1):
    shutil.rmtree(os.path.join(port, "target"), ignore_errors=True)
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    t0 = time.time()
    cmd = [shibac, "build"] + ([] if debug else ["--release"])
    p = subprocess.Popen(cmd, cwd=port, env=env, stdout=subprocess.DEVNULL,
                         stderr=subprocess.PIPE, text=True)
    lines, samples = [], []
    def read():
        assert p.stderr is not None
        for line in p.stderr:
            lines.append((time.time() - t0, line.rstrip()))
    reader = threading.Thread(target=read, daemon=True)
    reader.start()
    while p.poll() is None:
        out = subprocess.run(["ps", "-o", "rss=", "-p", str(p.pid)], capture_output=True, text=True).stdout.strip()
        if out:
            samples.append((time.time() - t0, int(out)))
            if int(out) > LIMIT_KB:
                p.kill()
        time.sleep(0.1)
    reader.join(2)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    cpu = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    peak = max(samples, key=lambda s: s[1], default=(0, 0))
    kind = "debug" if debug else "release"
    print(f"run {run} {kind}: exit {p.returncode} cpu {cpu:.1f}s peak {peak[1] / 2**20:.2f}GiB "
          f"at {peak[0]:.1f}s rusage {after.ru_maxrss / 2**30:.2f}GiB")
    for at, line in lines:
        if line.startswith(("  llvm part", "  llvm grow", "  llvm loads")):
            continue
        rss = max((r for t, r in samples if t <= at), default=0)
        print(f"  {at:6.2f}s {rss / 2**20:5.2f}G  {line[:100]}")
    if p.returncode != 0:
        print("\n".join(l for _, l in lines[-30:]))
        sys.exit(1)
