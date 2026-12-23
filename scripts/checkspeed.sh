#!/bin/sh
# CPU ceilings for the shibacode port's `check` loop, cache on, in a scratch copy.
#
#   sh scripts/checkspeed.sh [port-dir]    default: $GATE_PORT, else ../shibacode
#   sh scripts/checkspeed.sh --daemon [port-dir]   the same through a running daemon
#
# No-change and one-line-edit `check --no-daemon`: the median of three runs'
# user+sys against bench/check-budget.txt. Skips when there is no port.
# Over budget at 1-min load above CHECKSPEED_MAX_LOAD (6) prints `skipped (load X > T)`
# and exits 3, inconclusive; the numbers are still printed.
# `--daemon` prints `daemon no change` and `daemon edit` from the
# daemon's own CPU-s: a client's `/usr/bin/time` measures only the client.
# On Windows the CPU comes from scripts/cputime.py and the ceilings are `noop_windows` and
# `edit_windows`: the others were measured on an Apple M3 Max.
set -eu
export LC_ALL=C # CPU-s are compared as numbers: a comma locale prints `0,12`
root=$(cd "$(dirname "$0")/.." && pwd)
. "$root/scripts/winhost.sh"
daemon=0
if [ "${1:-}" = --daemon ]; then
  daemon=1
  shift
fi
main=$(dirname "$(git -C "$root" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || echo "$root/.git")")
port=${1:-${GATE_PORT:-$(dirname "$main")/shibacode}}
if [ ! -f "$port/shiba.toml" ]; then
  echo "checkspeed: no port at $port; skipped" >&2
  exit 0
fi
shibac=${SHIBAC:-${CARGO_TARGET_DIR:-$root/target}/release/shibac}
if [ -n "$on_windows" ]; then
  [ "$daemon" = 0 ] || { echo "checkspeed: no daemon on Windows" >&2; exit 1; }
  python=$(find_python)
fi
work=$(mktemp -d)
trap 'cd "$root"; rm -rf "$work"' EXIT
mkdir "$work/port"
git -C "$port" archive HEAD | tar -xf - -C "$work/port"
if [ -n "$on_windows" ]; then
  copy_tree "$root" "$work/shibalang" packages
else
  ln -s "$root" "$work/shibalang"
fi
cd "$work/port"
export SHIBA_DAEMON=0 SHIBA_IGNORE_PIN=1
unset SHIBA_INCREMENTAL
probe=src/base/dir_grant.shiba
cpu() { # user+sys of one check
  if [ -n "$on_windows" ]; then
    "$python" "$(cygpath -w "$root/scripts/cputime.py")" "$(cygpath -w "$work/out")" "$(cygpath -w "$work/err")" \
      "$(cygpath -w "$shibac")" check "$unsandboxed" >"$work/cpu" || { tail -20 "$work/out" >&2; exit 1; }
    tr -d '\r' <"$work/cpu"
    return
  fi
  /usr/bin/time -p "$shibac" check >"$work/out" 2>"$work/err" || { tail -20 "$work/out" >&2; exit 1; }
  awk '/^user|^sys/ { s += $2 } END { printf "%.2f\n", s }' "$work/err"
}
edit() { # one new body line
  awk -v n="$1" '/let _probe = /{next} {print} /^pub fn within_root/{print "    let _probe = " n}' "$probe" >"$work/p"
  cmp -s "$work/p" "$probe" && { echo "checkspeed: the probe line is missing" >&2; exit 1; }
  cp "$work/p" "$probe"
}
median() { sort -n | awk '{ v[NR] = $1 } END { if (NR == 3) print v[2] }'; } # nothing unless all three ran
measured() { # measured <label> <CPU-s>: a `check` that failed left no number, which would read as cheap
  case $2 in '' | *[!0-9.]*) echo "checkspeed: $1: a \`check\` failed; no measurement" >&2; exit 1 ;; esac
}
load1() { # 1-minute load; /proc/loadavg on Linux
  if [ -n "${CHECKSPEED_LOADAVG:-}" ]; then $CHECKSPEED_LOADAVG
  elif [ -r /proc/loadavg ]; then cat /proc/loadavg
  else sysctl -n vm.loadavg; fi | awk '{ gsub(/[{}]/, ""); print $1 }'; }
ncpu() { sysctl -n hw.ncpu 2>/dev/null || nproc; } # Nproc on Linux
settle() { # CPU-s inflate under load; wait (up to 10 min) for load <= CPUs. Only `retry` waits
  n=$(ncpu) waited=0 w=${CHECKSPEED_WAIT:-600}
  while [ "$(awk -v l="$(load1)" -v n="$n" 'BEGIN { print (l > n) }')" = 1 ] && [ "$waited" -lt "$w" ]; do
    [ "$waited" = 0 ] && echo "checkspeed: load $(load1) > $n CPUs; waiting" >&2
    sleep $((w < 15 ? w : 15)); waited=$((waited + 15))
  done
}
# Measured at once: load only adds CPU-s, so a pass under it is a pass.
retry() { # Over budget, load now above CPUs: settle, one fresh run decides
  n=$(ncpu)
  [ -z "${CHECKSPEED_RETRIED:-}" ] && [ "$(awk -v l="$(load1)" -v n="$n" 'BEGIN { print (l > n) }')" = 1 ] || return 0
  echo "checkspeed: over budget at load $(load1) > $n CPUs; settling and measuring once more" >&2
  settle
  CHECKSPEED_RETRIED=1 sh "$root/scripts/checkspeed.sh" $([ "$daemon" = 1 ] && echo --daemon) "$port"
  exit $?
}
skip_loaded() { # Over budget above CHECKSPEED_MAX_LOAD (default 6) is the machine's, not the code's
  max=${CHECKSPEED_MAX_LOAD:-6} l=$(load1)
  [ "$(awk -v l="$l" -v m="$max" 'BEGIN { print (l > m) }')" = 1 ] || return 0
  echo "checkspeed: skipped (load $l > $max)"
  exit 3
}
budget() { sed -n "s/^$1=//p" "$root/bench/check-budget.txt"; }
if [ "$daemon" = 1 ]; then
  # The daemon's CPU, not the client's. `daemon status` names the pid of
  # the daemon serving *this* copy, so another worktree's is never measured.
  export SHIBA_DAEMON=1
  unset SHIBA_TIMINGS SHIBA_TIME_PASSES
  "$shibac" check >/dev/null 2>&1 || true
  "$shibac" check >/dev/null 2>&1 || true
  pid=$("$shibac" daemon status 2>/dev/null | sed -n 's/.*(pid \([0-9]*\).*/\1/p')
  [ -n "$pid" ] || { echo "checkspeed: no daemon for $PWD" >&2; exit 1; }
  # A daemon left behind would serve the next run from a deleted cwd, so it is
  # stopped before the scratch copy it serves goes away.
  trap '"$shibac" daemon stop >/dev/null 2>&1 || true; rm -rf "$work"' EXIT
  dcpu() { # the daemon's own CPU-s; empty when it is gone
    t=$(ps -o time= -p "$pid" 2>/dev/null)
    [ -n "$t" ] || return 1
    printf '%s\n' "$t" | awk -F'[:.]' '{ print $1*60+$2+$3/100 }'
  }
  tick() { # one check's daemon CPU-s; fails rather than print a bad number
    a=$(dcpu) || return 1
    "$shibac" check >/dev/null 2>&1 || return 1
    b=$(dcpu) || return 1
    echo "$b - $a" | bc
  }
  dnoop=$(for _ in 1 2 3; do tick || exit 1; done | median)
  dedit=$(for n in 1 2 3; do edit "$n"; tick || exit 1; done | median)
  measured 'daemon no change' "$dnoop"
  measured 'daemon edit' "$dedit"
  echo "checkspeed: daemon no change $dnoop, daemon edit $dedit CPU-s [load $(load1)]"
  # The daemon's lines have ceilings of their own, checked the way the
  # in-process ones are.
  bad=0
  for pair in "daemon_noop $dnoop" "daemon_edit $dedit"; do
    set -- $pair
    limit=$(budget "$1")
    if [ "$(awk -v g="$2" -v l="$limit" 'BEGIN { print (g <= l) }')" != 1 ]; then
      echo "checkspeed: $1 $2 CPU-s > budget $limit" >&2
      bad=1
    fi
  done
  [ "$bad" = 0 ] || { retry; skip_loaded; }
  exit "$bad"
fi
cold=$(cpu)
noop=$(for _ in 1 2 3; do cpu; done | median)
edited=$(for n in 1 2 3; do edit "$n"; cpu; done | median)
measured 'no change' "$noop"
measured edit "$edited"
echo "checkspeed: cold $cold, no change $noop, edit $edited CPU-s [load $(load1)]"
bad=0
for pair in "noop $noop" "edit $edited"; do
  set -- $pair
  limit=$(budget "$1${on_windows:+_windows}")
  [ -n "$limit" ] || { echo "checkspeed: no $1${on_windows:+_windows}= in bench/check-budget.txt" >&2; exit 1; }
  if [ "$(awk -v g="$2" -v l="$limit" 'BEGIN { print (g <= l) }')" != 1 ]; then
    echo "checkspeed: $1 $2 CPU-s > budget $limit" >&2
    bad=1
  fi
done
[ "$bad" = 0 ] || { retry; skip_loaded; }
exit "$bad"
