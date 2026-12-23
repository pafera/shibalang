#!/bin/sh
# Retired instructions (G) per runtime benchmark: shiba through Cranelift and
# LLVM, Rust and C. Needs target/release/shibac (LLVM) and target/clif/release/shibac
# (`cargo build --release -p shibac --no-default-features --target-dir target/clif`).
#
#   sh bench/runtime/count.sh              every program
#   sh bench/runtime/count.sh nbody life   some
#   SPLIT=8 sh bench/runtime/count.sh      also build with SHIBA_LLVM_SPLIT=8,
#                                          which splits every program whatever
#                                          its size, and compare
# SHIBA_BENCH_PROFILE=fastrel uses shibac built with `--profile fastrel`.
set -eu
root=$(cd "$(dirname "$0")/../.." && pwd)
bench="$root/bench/runtime"
work="$bench/target/count"
profile=${SHIBA_BENCH_PROFILE:-release}
split=${SPLIT:-}
clif="$root/target/clif/$profile/shibac"
llvm="$root/target/$profile/shibac"
for tool in "$clif" "$llvm"; do
  [ -x "$tool" ] || { echo "missing $tool: see CONTRIBUTING.md" >&2; exit 1; }
done
count() { /usr/bin/time -l "$1" 2>&1 >/dev/null | awk '/instructions retired/{printf "%.2f", $1/1e9}'; }
names=${*:-$(cd "$bench" && for d in */; do [ -f "$d/main.shiba" ] && printf '%s ' "${d%/}"; done)}
if [ -n "$split" ]; then
  printf "%-12s %7s %7s %7s %7s %7s %8s %8s %9s\n" \
    bench clif llvm split rust c llvm/c llvm/rust split/llvm
else
  printf "%-12s %7s %7s %7s %7s %8s %8s\n" bench clif llvm rust c llvm/c llvm/rust
fi
over=""
for n in $names; do
  d="$work/$n"; rm -rf "$d"; mkdir -p "$d/clif/src" "$d/llvm/src"
  for k in clif llvm; do
    cp "$bench/$n/main.shiba" "$d/$k/src/"
    printf '[package]\nname = "%s"\nversion = "0.1.0"\n\n[profile.release]\nbackend = "%s"\n' \
      "$n" "$([ $k = clif ] && echo cranelift || echo llvm)" > "$d/$k/shiba.toml"
  done
  if [ -n "$split" ]; then
    mkdir -p "$d/split/src"
    cp "$bench/$n/main.shiba" "$d/split/src/"
    printf '[package]\nname = "%s"\nversion = "0.1.0"\n\n[profile.release]\nbackend = "llvm"\n' \
      "$n" > "$d/split/shiba.toml"
  fi
  (cd "$d/clif" && SHIBA_DAEMON=0 "$clif" build --release >b.log 2>&1) || { echo "$n: cranelift build failed"; sed -n 1,20p "$d/clif/b.log"; exit 1; }
  (cd "$d/llvm" && SHIBA_DAEMON=0 "$llvm" build --release >b.log 2>&1) || { echo "$n: llvm build failed"; sed -n 1,20p "$d/llvm/b.log"; exit 1; }
  if [ -n "$split" ]; then
    (cd "$d/split" && SHIBA_LLVM_SPLIT=$split SHIBA_DAEMON=0 "$llvm" build --release >b.log 2>&1) || { echo "$n: split build failed"; sed -n 1,20p "$d/split/b.log"; exit 1; }
  fi
  rustc -O "$bench/$n/main.rs" -o "$d/rust"
  cc -O2 -ffp-contract=off "$bench/$n/main.c" -o "$d/c"
  for k in clif llvm; do
    cp "$d/$k/target/shiba/release/$n" "$d/$k.exe" 2>/dev/null || cp "$d/$k/target/shiba/release/main" "$d/$k.exe"
  done
  if [ -n "$split" ]; then
    cp "$d/split/target/shiba/release/$n" "$d/split.exe" 2>/dev/null || cp "$d/split/target/shiba/release/main" "$d/split.exe"
  fi
  ref=$("$d/c"); status=ok
  for exe in "$d/clif.exe" "$d/llvm.exe" "$d/rust"; do
    [ "$("$exe")" = "$ref" ] || status="MISMATCH($(basename "$exe"))"
  done
  a=$(count "$d/clif.exe"); b=$(count "$d/llvm.exe"); r=$(count "$d/rust"); c=$(count "$d/c")
  if [ -n "$split" ]; then
    [ "$("$d/split.exe")" = "$ref" ] || status="MISMATCH(split)"
    s=$(count "$d/split.exe")
    pct=$(echo "($s - $b) / $b * 100" | bc -l)
    printf "%-12s %7s %7s %7s %7s %7s %7.2fx %7.2fx %8.2f%% %s\n" "$n" "$a" "$b" "$s" "$r" "$c" \
      "$(echo "$b/$c" | bc -l)" "$(echo "$b/$r" | bc -l)" "$pct" "$status"
    case $(echo "($pct > 2) || ($pct < -2)" | bc -l) in
      1) over="$over $n" ;;
    esac
  else
    printf "%-12s %7s %7s %7s %7s %7.2fx %7.2fx %s\n" "$n" "$a" "$b" "$r" "$c" \
      "$(echo "$b/$c" | bc -l)" "$(echo "$b/$r" | bc -l)" "$status"
  fi
done
if [ -n "$over" ]; then
  echo "split instructions differ from unsplit by more than 2%:$over"
fi
