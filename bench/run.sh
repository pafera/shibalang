#!/bin/sh
# Time the compiler on a generated 100k-line package.
#
#   sh bench/run.sh                        generate and time
#   sh bench/run.sh 1.1                    also fail when `check` takes longer than 1.1 s
#   sh bench/run.sh --baseline PATH 1.25   compare against PATH's `check`: fail when
#                                          this tree's is more than 1.25x as slow
#   sh bench/run.sh --incremental [LIMIT]  fail when rebuilding after a one-function
#                                          edit takes longer than LIMIT s (default 0.2)
#   sh bench/run.sh --nochange [LIMIT]     time a second identical build and fail
#                                          over LIMIT s
#
# `check` is run three times and the fastest counts, which keeps a noisy
# machine from failing the gate. It runs without the incremental cache: with it,
# the second and third would only print what the first one stored. A command that
# fails fails the script.
set -eu
(set -o pipefail) 2>/dev/null && set -o pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
# Own target dir: a no-LLVM build must not clobber target/release/shibac.
target="$root/target/clif"
shibac="$target/release/shibac"
dir="$root/bench/generated"

baseline=""
incremental=""
nochange=""
if [ "${1:-}" = "--incremental" ]; then
  incremental=${2:-0.2}
  shift $(($# < 2 ? $# : 2))
fi
if [ "${1:-}" = "--nochange" ]; then
  nochange=${2:-0.03}
  shift $(($# < 2 ? $# : 2))
fi
if [ "${1:-}" = "--baseline" ]; then
  baseline=${2:?--baseline needs a path to a compiler}
  shift 2
  # The comparison runs from the bench directory, so the path must be absolute.
  case $baseline in
    /*) ;;
    *) baseline=$(cd "$(dirname "$baseline")" && pwd)/$(basename "$baseline") ;;
  esac
fi
limit=${1:-}

cargo build --release --locked -p shibac --no-default-features --target-dir "$target" >/dev/null
cargo run -q --release --locked -p shibac --no-default-features --target-dir "$target" --example gen_bench -- "$dir" >/dev/null

cd "$dir"
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
# `check` starts a daemon by default, and this script times the
# in-process compiler (as scripts/checkspeed.sh does).
export SHIBA_DAEMON=0

# Seconds the command took, in `real`; the command's own failure is fatal.
seconds() {
  if ! /usr/bin/time -p "$@" >/dev/null 2>"$tmp"; then
    cat "$tmp" >&2
    echo "bench: \`$*\` failed" >&2
    exit 1
  fi
  awk '$1 == "real" { print $2 }' "$tmp"
}

if [ -n "$nochange" ]; then
  # Two warm builds: the first records the tree stamp, the second takes the
  # fast path. Its stamp is skipped when a file changed in the last 2 s, so
  # wait that long first.
  unset SHIBA_INCREMENTAL
  seconds "$shibac" build >/dev/null
  sleep 2.1
  seconds "$shibac" build >/dev/null
  t=$(seconds "$shibac" build)
  echo "no-change build ${t}s"
  awk -v got="$t" -v limit="$nochange" 'BEGIN {
    if (got + 0 > limit + 0) {
      printf "no-change build %.3fs exceeds the %.3fs limit\n", got, limit
      exit 1
    }
  }'
  exit 0
fi

if [ -n "$incremental" ]; then
  # Debug `build` with the cache on: one warm build, then three edits to the
  # reachable `count_tom0500`, each timed.
  unset SHIBA_INCREMENTAL
  file=src/m0500.shiba
  saved=$(mktemp)
  edited=$(mktemp)
  cp "$file" "$saved"
  trap 'cp "$saved" "$file"; rm -f "$tmp" "$saved" "$edited"' EXIT
  trap 'exit 1' HUP INT TERM
  seconds "$shibac" build >/dev/null
  best=""
  prev=1
  for next in 2 3 1; do
    sed "s/total = total - $prev\$/total = total - $next/" "$file" >"$edited"
    if cmp -s "$file" "$edited"; then
      echo "bench: \`total = total - $prev\` not found in $file" >&2
      exit 1
    fi
    mv "$edited" "$file"
    t=$(seconds "$shibac" build)
    echo "edit $prev -> $next: build ${t}s"
    if [ -z "$best" ] || awk -v t="$t" -v best="$best" 'BEGIN { exit !(t + 0 < best + 0) }'; then
      best=$t
    fi
    prev=$next
  done
  echo "incremental build ${best}s (best of 3)"
  awk -v got="$best" -v limit="$incremental" 'BEGIN {
    if (got + 0 > limit + 0) {
      printf "incremental build %.2fs exceeds the %.2fs limit\n", got, limit
      exit 1
    }
  }'
  exit 0
fi

# The fastest of three `check` runs, in seconds.
best_check() {
  best=""
  for _ in 1 2 3; do
    t=$(seconds env SHIBA_INCREMENTAL=0 "$1" check)
    if [ -z "$best" ] || awk -v t="$t" -v best="$best" 'BEGIN { exit !(t + 0 < best + 0) }'; then
      best=$t
    fi
  done
  echo "$best"
}

check=$(best_check "$shibac")
build=$(seconds "$shibac" build)
echo "check ${check}s"
echo "build ${build}s"

if [ -n "$baseline" ]; then
  base=$(best_check "$baseline")
  echo "baseline ${base}s"
  awk -v got="$check" -v base="$base" -v limit="${limit:-1.25}" 'BEGIN {
    if (got + 0 > (base + 0) * limit) {
      printf "check %.2fs exceeds %.2fx the baseline %.2fs\n", got, limit, base
      exit 1
    }
  }'
  exit 0
fi

if [ -n "$limit" ]; then
  awk -v got="$check" -v limit="$limit" 'BEGIN {
    if (got + 0 > limit + 0) {
      printf "check %.2fs exceeds the %.2fs limit\n", got, limit
      exit 1
    }
  }'
fi
