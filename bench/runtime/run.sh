#!/bin/sh
# Time the runtime benchmarks: the same algorithm in shiba, Rust and C.
#
#   sh bench/runtime/run.sh            build everything, 11 interleaved runs each
#   RUNS=5 sh bench/runtime/run.sh     fewer runs
#
# Each program prints one line; the three must agree byte for byte, and the
# script fails when they do not. Times are CPU seconds, medians of the runs, and the ratio
# is to the C build of the same program.
# Instruction counts, which a loaded machine doesn't skew: count.sh.
#
# Split leg: SPLIT=8 first builds every program with SHIBA_LLVM_SPLIT=8
# (which splits whatever the size) and compares retired instructions, median of
# 3, old against new. An unsplit program never meets a cross-partition limit.
#   SPLIT=8 sh bench/runtime/run.sh               new vs new (sanity)
#   SPLIT=8 OLD_IMPORT=50 sh bench/runtime/run.sh old = same binary at IMPORT 50
#   SPLIT=8 OLD_SHIBAC=/path/shibac ...           old = another compiler
#   SPLIT_ONLY=1                                  run only this leg
# Fails when a program does not split (loads has one entry) or moves over 2%.
set -eu
(set -o pipefail) 2>/dev/null && set -o pipefail

root=$(cd "$(dirname "$0")/../.." && pwd)
dir="$root/bench/runtime"
work="$dir/target"
shibac="$root/target/release/shibac"
runs=${RUNS:-11}

if [ ! -x "$shibac" ]; then
  echo "build the compiler first: cargo build --release -p shibac" >&2
  exit 1
fi

if [ -n "${SPLIT:-}" ]; then
  sw="$root/target/bench-split"
  old=${OLD_SHIBAC:-$shibac}
  icount() { /usr/bin/time -l "$1" 2>&1 >/dev/null | awk '/instructions retired/{print $1}'; }
  imedian() { for _ in 1 2 3; do icount "$1"; done | sort -n | sed -n 2p; }
  printf "%-12s %7s %12s %12s %9s\n" "split $SPLIT" parts old_G new_G new/old
  bad=""
  for program in "$dir"/*/; do
    program=${program%/}; name=$(basename "$program")
    [ -f "$program/main.shiba" ] || continue
    for arm in old new; do
      t="$sw/$name/$arm"; rm -rf "$t"; mkdir -p "$t/src"
      printf '[package]\nname = "%s"\nversion = "0.1.0"\n' "$name" > "$t/shiba.toml"
      cp "$program/main.shiba" "$t/src/main.shiba"
    done
    ( cd "$sw/$name/old" && env ${OLD_IMPORT:+SHIBA_LLVM_IMPORT=$OLD_IMPORT} SHIBA_LLVM_SPLIT=$SPLIT SHIBA_DAEMON=0 "$old" build --release >b.log 2>&1 ) || { echo "$name: old split build failed" >&2; exit 1; }
    ( cd "$sw/$name/new" && SHIBA_LLVM_TIME=1 SHIBA_LLVM_SPLIT=$SPLIT SHIBA_DAEMON=0 "$shibac" build --release >b.log 2>&1 ) || { echo "$name: new split build failed" >&2; exit 1; }
    parts=$(sed -n 's/^ *llvm loads: \[\(.*\)\]/\1/p' "$sw/$name/new/b.log" | awk -F, '{print NF}')
    exe_old="$sw/$name/old/target/shiba/release/$name"; [ -x "$exe_old" ] || exe_old="$sw/$name/old/target/shiba/release/main"
    exe_new="$sw/$name/new/target/shiba/release/$name"; [ -x "$exe_new" ] || exe_new="$sw/$name/new/target/shiba/release/main"
    a=$(imedian "$exe_old"); b=$(imedian "$exe_new")
    [ -n "$a" ] && [ -n "$b" ] || { echo "$name: no instruction count" >&2; exit 1; }
    pct=$(echo "($b - $a) / $a * 100" | bc -l)
    printf "%-12s %7s %12s %12s %8.2f%%\n" "$name" "${parts:-0}" "$a" "$b" "$pct"
    [ "${parts:-0}" -gt 1 ] || bad="$bad $name(not split)"
    [ "$(echo "$pct > 2" | bc -l)" = 0 ] || bad="$bad $name"
  done
  if [ -n "$bad" ]; then
    echo "split leg: more than 2% slower, or not split:$bad" >&2
    exit 1
  fi
  [ -z "${SPLIT_ONLY:-}" ] || exit 0
fi

for program in "$dir"/*/; do
  program=${program%/}
  name=$(basename "$program")
  [ -f "$program/main.shiba" ] || continue
  mkdir -p "$work/$name/src"
  printf '[package]\nname = "%s"\nversion = "0.1.0"\n' "$name" > "$work/$name/shiba.toml"
  cp "$program/main.shiba" "$work/$name/src/main.shiba"
  ( cd "$work/$name" && "$shibac" build --release >build.log 2>&1 ) || {
    echo "$name: shibac build failed" >&2
    sed -n '1,20p' "$work/$name/build.log" >&2
    exit 1
  }
  cp "$work/$name/target/shiba/release/$name" "$work/$name/shiba" 2>/dev/null ||
    cp "$work/$name/target/shiba/release/main" "$work/$name/shiba"
  rustc -O "$program/main.rs" -o "$work/$name/rust" 2>"$work/$name/rust.log" || {
    echo "$name: rustc failed" >&2
    sed -n '1,20p' "$work/$name/rust.log" >&2
    exit 1
  }
  # `-ffp-contract=off`: an unfused multiply+add is what shiba and Rust emit, so
  # the C build must not contract one either or the outputs drift on a boundary.
  cc -O2 -ffp-contract=off "$program/main.c" -o "$work/$name/c" || {
    echo "$name: cc failed" >&2
    exit 1
  }
done

python3 - "$work" "$runs" <<'PY'
import resource, statistics, subprocess, sys

def cpu():
    used = resource.getrusage(resource.RUSAGE_CHILDREN)
    return used.ru_utime + used.ru_stime

work, runs = sys.argv[1], int(sys.argv[2])
names = sorted(p for p in __import__("os").listdir(work) if p != "target")
print(f"{'program':<14}{'shiba':>9}{'rust':>9}{'c':>9}{'shiba/c':>9}{'rust/c':>8}")
failed = False
for name in names:
    langs = ["shiba", "rust", "c"]
    outs = {}
    for lang in langs:
        out = subprocess.run([f"{work}/{name}/{lang}"], capture_output=True, text=True)
        if out.returncode != 0:
            print(f"{name:<14} {lang} exited {out.returncode}: {out.stderr.strip()}")
            failed = True
        outs[lang] = out.stdout
    if len(set(outs.values())) != 1:
        print(f"{name:<14} outputs differ: {outs}")
        failed = True
        continue
    times = {lang: [] for lang in langs}
    for _ in range(runs):
        for lang in langs:
            start = cpu()
            subprocess.run([f"{work}/{name}/{lang}"], capture_output=True)
            times[lang].append(cpu() - start)
    med = {lang: statistics.median(times[lang]) for lang in langs}
    print(
        f"{name:<14}{med['shiba']:>8.3f}s{med['rust']:>8.3f}s{med['c']:>8.3f}s"
        f"{med['shiba'] / med['c']:>8.2f}x{med['rust'] / med['c']:>7.2f}x"
    )
sys.exit(1 if failed else 0)
PY
