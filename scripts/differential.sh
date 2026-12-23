#!/bin/sh
# rustc as the semantic oracle: each Rust program is built by rustc -O and run
# by `shibac run` (debug; `--release` too with DIFF_RELEASE=1); stdout and the
# exit status must match.
#
#   sh scripts/differential.sh              the whole corpus
#   sh scripts/differential.sh a.rs b.rs    named programs
#
# Corpus: tests/differential/*.rs, tests/rust_habits/*.shiba (Rust text), and
# the eval and bench references listed in tests/differential/external.txt.
# SHIBAC picks the compiler (default target/debug/shibac); JOBS the parallelism.
# DIFF_BACKEND=cranelift: release profile backend, for a shibac without `llvm` (else E1018).
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
shibac=${SHIBAC:-$root/target/debug/shibac}
# `one` runs the compiler after `cd` into a package, so a relative
# SHIBAC (`target/debug/shibac`, as `ci.sh affected` passed it) names a file
# that is not there and every run fixture reports a false failure.
case $shibac in
  /*) ;;
  *) shibac=$PWD/$shibac ;;
esac
work=${DIFF_WORK:-${TMPDIR:-/tmp}/shiba-differential}

# Programs (by file name) known to differ, one line why. Keep this short.
KNOWN_DIFFERENT="
"

# Not run, one line why: not Rust, or not comparable.
SKIP="
39_tcp_server.shiba  serves on the network
01_map_entry_or_insert.shiba  std::collections::Map is not Rust
43_json_derive_std_json.shiba  std::json is not Rust
"

timed() { perl -e 'alarm 60; exec @ARGV' -- "$@"; }

one() { # one <file>: print "ok|FAIL <file> why"
  f=$1
  n=$(printf '%s' "$f" | sed "s|^$root/||" | tr '/.' '__')
  d=$work/$n
  rm -rf "$d"
  mkdir -p "$d/pkg/src"
  printf '[package]\nname = "p"\nversion = "0.1.0"\n' >"$d/pkg/shiba.toml"
  if [ -n "${DIFF_BACKEND:-}" ]; then printf '[profile.release]\nbackend = "%s"\n' "$DIFF_BACKEND" >>"$d/pkg/shiba.toml"; fi
  cp "$f" "$d/pkg/src/main.shiba"
  # A first line `// edition: 2024` picks the oracle's edition.
  edition=2021
  [ "$(head -n1 "$f")" = "// edition: 2024" ] && edition=2024
  if ! rustc --edition "$edition" -O -A warnings -o "$d/oracle" "$f" 2>"$d/rustc.err"; then
    echo "FAIL $f not valid Rust: $(head -n1 "$d/rustc.err")"
    return
  fi
  rc=0
  timed "$d/oracle" >"$d/want" 2>/dev/null </dev/null || rc=$?
  modes="run"
  [ "${DIFF_RELEASE:-0}" = 1 ] && modes="run run_--release"
  for mode in $modes; do
    flag=$(printf '%s' "$mode" | tr '_' ' ')
    got=0
    # shellcheck disable=SC2086
    (cd "$d/pkg" && timed "$shibac" $flag --diag human >"$d/got" 2>"$d/shibac.err" </dev/null) || got=$?
    # A panic is 101 under rustc and an abort (134) under shiba, by design.
    want_rc=$rc
    [ "$rc" = 101 ] && [ "$got" = 134 ] && want_rc=134
    if [ "$got" != "$want_rc" ]; then
      echo "FAIL $f [$flag] exit $got, rustc $rc: $(grep -m1 "^error" "$d/shibac.err" || head -n1 "$d/shibac.err")"
      return
    fi
    if ! cmp -s "$d/want" "$d/got"; then
      echo "FAIL $f [$flag] stdout differs: $(diff "$d/want" "$d/got" | head -n4 | tr '\n' '|')"
      return
    fi
  done
  echo "ok $f"
}

if [ "${1:-}" = --one ]; then
  one "$2"
  exit 0
fi

if [ ! -x "$shibac" ]; then
  echo "differential: build shibac first (cargo build -p shibac)" >&2
  exit 1
fi
command -v rustc >/dev/null || { echo "differential: no rustc" >&2; exit 1; }

if [ $# -gt 0 ]; then
  list=$(printf '%s\n' "$@")
else
  list=$(
    ls "$root"/tests/differential/*.rs "$root"/tests/rust_habits/*.shiba
    grep -v "^#" "$root/tests/differential/external.txt" | sed "s|^|$root/|"
  )
fi
mkdir -p "$work"
for s in $(printf "%s\n" "$SKIP" | cut -d" " -f1); do list=$(printf "%s\n" "$list" | grep -v "/$s\$"); done
jobs=${JOBS:-$( (nproc || sysctl -n hw.ncpu) 2>/dev/null || echo 4)}
export shibac work root DIFF_RELEASE="${DIFF_RELEASE:-0}" DIFF_BACKEND="${DIFF_BACKEND:-}"
printf '%s\n' "$list" | xargs -P "$jobs" -I{} sh "$0" --one {} | sort >"$work/results"
fail=0
total=0
while IFS= read -r line; do
  total=$((total + 1))
  base=$(basename "$(printf '%s' "$line" | cut -d' ' -f2)")
  known=0
  printf '%s\n' "$KNOWN_DIFFERENT" | grep -q "^$base " && known=1
  case $line in
    FAIL*)
      [ "$known" = 1 ] && continue
      echo "$line"
      fail=$((fail + 1))
      ;;
    ok*)
      if [ "$known" = 1 ]; then
        echo "FAIL $base passes now; take it off KNOWN_DIFFERENT"
        fail=$((fail + 1))
      fi
      ;;
  esac
done <"$work/results"
echo "differential: $total programs, $fail differ"
[ "$fail" = 0 ]
