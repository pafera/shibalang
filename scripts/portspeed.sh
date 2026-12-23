#!/bin/sh
# Gate the release build time of shibafileserver, the port of PaferaFileServer.
#
#   sh scripts/portspeed.sh [port-dir]     default: $SHIBA_PORT, else ../shibafileserver
#
# On scratch copies (the port is never written): `shibac build --release
# --no-daemon` clean, then two edits (a `!` inside the "Invalid path
# encoding for dirname" string). Checks, in order: no `llvm partial: retried
# whole`; per edit the main bin's `cgus built` <= built_max and `pfs` reuses
# its object; then best-of-3 wall times against bench/port-budget.txt.
# SHIBA_PORTSPEED_SCALE multiplies the budget; SHIBA_PORTSPEED_LOAD (default 4)
# is the 1-minute load to wait for, up to SHIBA_PORTSPEED_WAIT s (default 900).
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
port=${1:-${SHIBA_PORT:-$root/../shibafileserver}}
if [ ! -f "$port/shiba.toml" ]; then
  echo "portspeed: no port at $port (set SHIBA_PORT)" >&2
  exit 2
fi
port=$(cd "$port" && pwd)
budget=$root/bench/port-budget.txt
bv() { sed -n "s/^$1=//p" "$budget"; }
scale=${SHIBA_PORTSPEED_SCALE:-1}
built_max=$(bv built_max)

cargo build --release --locked -p shibac --manifest-path "$root/Cargo.toml"
PATH="$root/target/release:$PATH"
SHIBA_DAEMON=0 SHIBA_TIMINGS=1 SHIBA_LLVM_TIME=1
export PATH SHIBA_DAEMON SHIBA_TIMINGS SHIBA_LLVM_TIME

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
ln -s "$root" "$work/shibalang"

now() { python3 -c 'import time;print(time.time())'; }
load1() { uptime | sed 's/.*load averages*: *//' | awk '{gsub(",", "", $1); print $1}'; }
settle() {
  limit=${SHIBA_PORTSPEED_LOAD:-4}
  waited=0
  while [ "$(load1 | awk -v l="$limit" '{print ($1 <= l)}')" != 1 ]; do
    if [ "$waited" -ge "${SHIBA_PORTSPEED_WAIT:-900}" ]; then
      echo "portspeed: load $(load1) > $limit after ${waited}s" >&2
      return 1
    fi
    sleep 10
    waited=$((waited + 10))
  done
}
fail() { echo "portspeed: $*" >&2; exit 1; }

# build <log> -> prints wall seconds; fails on a retried-whole partial build.
build() {
  t0=$(now)
  shibac build --release --no-daemon >"$1" 2>&1 || { grep -v '^{' "$1" | tail -20 >&2; fail "build failed"; }
  t1=$(now)
  if grep -q "llvm partial: retried whole" "$1"; then
    fail "$2: llvm partial: retried whole"
  fi
  awk -v a="$t0" -v b="$t1" 'BEGIN { printf "%.2f\n", b - a }'
}
# check_cgus <log> <label>: two `incremental` lines (bins build in parallel, so
# unordered): the larger `built` is the main bin, the smaller is `pfs`.
check_cgus() {
  grep '^incremental ' "$1" | awk -v label="$2" -v max="$built_max" '
    { for (i = 1; i < NF; i++) if ($i == "built") v[NR] = $(i + 1) }
    END {
      if (NR != 2) { printf "portspeed: %s: %d incremental lines, want 2\n", label, NR; exit 1 }
      m = v[1] > v[2] ? v[1] : v[2]; p = v[1] > v[2] ? v[2] : v[1]
      if (m > max) { printf "portspeed: %s: main bin cgus built %d > %d\n", label, m, max; bad = 1 }
      if (p != 0) { printf "portspeed: %s: pfs cgus built %d, want 0\n", label, p; bad = 1 }
      exit bad }' >&2 \
    || exit 1
}
edit() { sed -i.bak "s/\(Invalid path encoding for dirname!*\)\"/\1!\"/" src/features/listing.shiba && rm -f src/features/listing.shiba.bak; }

best() { # best <current> <new>
  if [ -z "$1" ]; then echo "$2"; else awk -v a="$1" -v b="$2" 'BEGIN { print (b < a ? b : a) }'; fi
}

timed=1
c_best= f_best= s_best=
for round in 1 2 3; do
  rm -rf "$work/p"
  mkdir "$work/p"
  (cd "$port" && tar -cf - --exclude ./target --exclude ./.git .) | (cd "$work/p" && tar -xf -)
  cd "$work/p"
  if [ "$timed" = 1 ]; then settle || timed=0; fi
  echo "portspeed: round $round"
  c=$(build "$work/clean.log" clean)
  edit
  f=$(build "$work/e1.log" "first edit")
  check_cgus "$work/e1.log" "first edit"
  edit
  s=$(build "$work/e2.log" "second edit")
  check_cgus "$work/e2.log" "second edit"
  echo "portspeed:   clean $c s, first edit $f s, second edit $s s"
  c_best=$(best "$c_best" "$c")
  f_best=$(best "$f_best" "$f")
  s_best=$(best "$s_best" "$s")
  cd "$root"
done

echo "portspeed: best clean $c_best s, first edit $f_best s, second edit $s_best s"
if [ "$timed" = 0 ]; then
  echo "portspeed: SKIPPED wall times (host too loaded); deterministic checks passed" >&2
  exit 0
fi
bad=0
for k in clean:$c_best:clean_wall first:$f_best:first_edit second:$s_best:second_edit; do
  name=${k%%:*}; rest=${k#*:}; got=${rest%%:*}; key=${rest#*:}
  limit=$(awk -v b="$(bv "$key")" -v s="$scale" 'BEGIN { printf "%.2f", b * s }')
  if [ "$(awk -v g="$got" -v l="$limit" 'BEGIN { print (g <= l) }')" != 1 ]; then
    echo "portspeed: $name $got s > budget $limit s ($key)" >&2
    bad=1
  fi
done
[ "$bad" = 0 ] || exit 1
echo "portspeed: ok"
