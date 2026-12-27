#!/bin/sh
# Time the compiler on the generated package.
#
#   sh bench/port.sh          generate and time `check` and `build`
#   sh bench/port.sh 1.1      also fail when `check` takes longer than 1.1 s
#
# `bench/run.sh` times 1000 small modules of plain code, which is the shape of
# a generated test, not of a program someone wrote. This one is the shape the
# PaferaFileServer port has: 60 modules over six directories, each about 630
# lines, with `Map`/`Vec`/`String` fields, `Box<dyn Trait + Send>` handler
# tables, fn-pointer fields, a generic function with a `where` bound and the
# `match` over a boxed handler that a router writes.
#
# The fastest of three runs counts, so a noisy machine does not decide. They run
# without the incremental cache, as the second would only replay the first.
set -eu
(set -o pipefail) 2>/dev/null && set -o pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
shibac="$root/target/release/shibac"
dir="$root/bench/generated-server"
limit=${1:-}
tmp=$(mktemp)
trap 'rm -f "$tmp"' EXIT
export SHIBA_DAEMON=0 SHIBA_INCREMENTAL=0

if [ ! -x "$shibac" ]; then
  echo "build the compiler first: cargo build --release -p shibac" >&2
  exit 1
fi

cargo run -q --manifest-path "$root/Cargo.toml" -p shibac --example gen_bench -- "$dir" server
cd "$dir"

time_it() {
  best=""
  for _ in 1 2 3; do
    if ! /usr/bin/time -p "$@" >/dev/null 2>"$tmp"; then
      cat "$tmp" >&2
      exit 1
    fi
    real=$(awk '/^real/{print $2}' "$tmp")
    best=$(awk -v a="$real" -v b="$best" \
      'BEGIN { if (b == "" || a < b) print a; else print b }')
  done
  echo "$best"
}

modules=$(find src -name '*.shiba' | wc -l | tr -d ' ')
lines=$(find src -name '*.shiba' -exec cat {} + | wc -l | tr -d ' ')
check=$(time_it "$shibac" check)
build=$(time_it "$shibac" build)
printf 'server shape: %s modules, %s lines\n' "$modules" "$lines"
printf 'check %ss  build %ss\n' "$check" "$build"

if [ -n "$limit" ] && awk -v a="$check" -v b="$limit" 'BEGIN { exit !(a > b) }'; then
  echo "check ${check}s is over the ${limit}s limit" >&2
  exit 1
fi
