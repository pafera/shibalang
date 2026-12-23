#!/bin/sh
# Differential test for incremental builds (SPEC §11.6.1): the same sources
# are built twice, once incrementally and once from clean, and the two builds
# must agree on exit code, diagnostics and program output. The wall-clock
# ratio is reported, not gated.
#
#   sh tests/incremental/findlite.sh
#   SHIBA_INC_EDITS=5 sh tests/incremental/findlite.sh   # stop after edit 5
#   SHIBA_INC_DAEMON=0 sh tests/incremental/findlite.sh  # skip the daemon pass
#   SHIBA_INC_KEEP=1 sh tests/incremental/findlite.sh    # keep the temp tree
#   SHIBAFD=../shibafd sh tests/incremental/findlite.sh  # the checkout of shibafd
#
# Not wired into `cargo test`: it needs minutes of builds and the fd-diff
# corpus. Run it by hand after touching the incremental cache, the driver or
# the codegen.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
# One LLVM build: debug and the daemon use Cranelift, release LLVM.
release=$root/target/release/shibac
clif=$release
backend=llvm
if [ ! -x "$release" ]; then
  echo "build the compiler first: cargo build --release -p shibac" >&2
  exit 1
fi

tmp=$(mktemp -d)
cleanup() {
  if [ "${SHIBA_INC_DAEMON:-1}" != 0 ]; then
    "$clif" daemon stop >/dev/null 2>&1 || true
  fi
  if [ "${SHIBA_INC_KEEP:-0}" = 1 ]; then
    echo "kept $tmp"
  else
    rm -rf "$tmp"
  fi
}
trap cleanup EXIT

inc=$tmp/inc
clean=$tmp/clean
logs=$tmp/logs
mkdir -p "$inc" "$clean" "$logs"
: >"$tmp/stats.txt"

# Copy a source tree without the target directory, which holds the cache the
# incremental build is about.
copy_tree() {
  mkdir -p "$2"
  if command -v rsync >/dev/null 2>&1; then
    rsync -a --exclude target "$1/" "$2/"
  else
    mkdir -p "$2"
    (cd "$1" && tar -cf - --exclude target .) | (cd "$2" && tar -xf -)
  fi
}

# The port is its own checkout, whose regex dependency is written
# `../../shibalang/packages/regex`; the copies keep that relative shape.
shibafd=${SHIBAFD:-$root/../shibafd}
if [ ! -d "$shibafd/src" ]; then
  echo "the fd port is not at $shibafd; set SHIBAFD" >&2
  exit 1
fi
copy_tree "$shibafd" "$inc/projects/shibafd"
copy_tree "$root/packages/regex" "$inc/projects/shibalang/packages/regex"

# The global ignore files the corpus's ignore cases read.
mkdir -p "$tmp/config/git" "$tmp/config/fd"
printf 'global-ignored.txt\n' >"$tmp/config/git/ignore"
printf 'fd-global-ignored.txt\n' >"$tmp/config/fd/ignore"
XDG_CONFIG_HOME=$tmp/config
export XDG_CONFIG_HOME
unset LS_COLORS NO_COLOR

sh "$shibafd/tests/fd-diff/corpus.sh" "$tmp/corpus" >/dev/null

total=0
passed=0
failed=0
fail_note=""

note() {
  total=$((total + 1))
  if [ "$1" = PASS ]; then
    passed=$((passed + 1))
    printf 'PASS %s\n' "$2"
  else
    failed=$((failed + 1))
    printf 'FAIL %s -- %s\n' "$2" "$3"
    fail_note="$fail_note $2"
  fi
}

# The seconds a build took, from /usr/bin/time -p's own file.
seconds_of() {
  awk '$1 == "real" { print $2 }' "$1" 2>/dev/null || echo 0
}

# `inc` and `clean` name the same sources, so a diagnostic's path is the only
# thing that differs. The `SHIBA_TIMINGS=1` block is dropped: it measures the
# machine, not the build's behaviour.
normalise() {
  sed -e "s|$tmp|<root>|g" -e "s|/inc/|/|g" -e "s|/clean/|/|g" "$1" |
    grep -v -E '^(std skips  |incremental checked |replay$|  mono: |  [a-z]+ +[0-9.]+ ms cpu$)' |
    grep -v -E '^[a-z-]+ +[0-9.]+ ms$' || true
}

# One incremental build, and the clean build of the same sources.
run_build() { # run_build <shibac> <args> <daemon> <dir> <out-prefix>
  status=0
  if [ "$3" = 1 ]; then
    # `SHIBA_TIMINGS` would make the client build in-process.
    (cd "$4" && SHIBA_DAEMON=1 /usr/bin/time -p -o "$5.time" \
      "$1" build $2 >"$5.out" 2>"$5.err") || status=$?
  else
    (cd "$4" && SHIBA_DAEMON=0 SHIBA_TIMINGS=1 /usr/bin/time -p -o "$5.time" \
      "$1" build $2 >"$5.out" 2>"$5.err") || status=$?
  fi
  return 0
}

# How many builds the daemon of the incremental copy has served.
served() {
  (cd "$inc/projects/shibafd" && "$clif" daemon status 2>/dev/null) |
    sed -n 's/.*, \([0-9][0-9]*\) builds*).*/\1/p'
}

# Compare the two binaries over every case the fd differential harness runs.
run_cases() { # run_cases <inc-binary> <clean-binary> <log>
  rc_inc=$1
  rc_clean=$2
  rc_log=$3
  : >"$rc_log"
  (cd "$tmp/corpus" && {
    bad=0
    while IFS= read -r line || [ -n "$line" ]; do
      case $line in
        ''|'#'*) continue ;;
      esac
      eval "set -- $line"
      is=0
      cs=0
      "$rc_inc" "$@" 2>"$tmp/inc.case.err" | LC_ALL=C sort >"$tmp/inc.case" || is=$?
      "$rc_clean" "$@" 2>"$tmp/clean.case.err" | LC_ALL=C sort >"$tmp/clean.case" || cs=$?
      if [ "$is" -ne "$cs" ] || ! cmp -s "$tmp/inc.case" "$tmp/clean.case" ||
        ! cmp -s "$tmp/inc.case.err" "$tmp/clean.case.err"; then
        bad=$((bad + 1))
        if [ "$bad" -le 5 ]; then
          printf '  case [%s]: exit %s vs %s\n' "$line" "$is" "$cs" >>"$rc_log"
        fi
      fi
    done <"$shibafd/tests/fd-diff/cases.txt"
    [ "$bad" -eq 0 ] || exit 1
  })
}

edit_index=0
while IFS= read -r line || [ -n "$line" ]; do
  case $line in
    ''|'#'*) continue ;;
  esac
  edit_index=$((edit_index + 1))
  if [ -n "${SHIBA_INC_EDITS:-}" ] && [ "$edit_index" -gt "$SHIBA_INC_EDITS" ]; then
    break
  fi
  file=$(printf '%s\n' "$line" | cut -d' ' -f1)
  name=$(printf '%s\n' "$line" | cut -d' ' -f2)
  expr=$(printf '%s\n' "$line" | cut -d' ' -f3- | sed 's/ *$//')
  target=$inc/projects/shibafd/$file
  cp "$target" "$tmp/before"
  if [ "$expr" = "-" ]; then
    touch "$target"
  else
    sed -e "$expr" "$target" >"$tmp/edited"
    mv "$tmp/edited" "$target"
  fi
  if [ "$expr" != "-" ] && cmp -s "$tmp/before" "$target"; then
    echo "FAIL $name -- the edit did not apply" >&2
    exit 1
  fi

  for profile in debug release daemon; do
    case $profile in
      debug) shibac=$clif; args=""; daemon=0; out=debug ;;
      release) shibac=$release; args="--release"; daemon=0; out=release ;;
      daemon)
        if [ "${SHIBA_INC_DAEMON:-1}" = 0 ]; then
          continue
        fi
        shibac=$clif; args=""; daemon=1; out=debug
        ;;
    esac

    before=$(served)
    run_build "$shibac" "$args" "$daemon" "$inc/projects/shibafd" "$logs/inc"
    inc_status=$status
    if [ "$daemon" = 1 ] && [ "$(served)" = "${before:-0}" ]; then
      note FAIL "$name $profile" "the daemon did not serve the build"
      continue
    fi
    inc_seconds=$(seconds_of "$logs/inc.time")

    rm -rf "$clean"
    mkdir -p "$clean"
    copy_tree "$inc/projects/shibafd" "$clean/projects/shibafd"
    copy_tree "$inc/projects/shibalang/packages/regex" "$clean/projects/shibalang/packages/regex"
    run_build "$shibac" "$args" 0 "$clean/projects/shibafd" "$logs/clean"
    clean_status=$status
    clean_seconds=$(seconds_of "$logs/clean.time")

    if [ "$inc_status" -ne "$clean_status" ]; then
      note FAIL "$name $profile" "exit $inc_status vs $clean_status"
      continue
    fi
    normalise "$logs/inc.err" >"$logs/inc.norm"
    normalise "$logs/clean.err" >"$logs/clean.norm"
    if ! cmp -s "$logs/inc.norm" "$logs/clean.norm"; then
      note FAIL "$name $profile" "diagnostics differ"
      diff -u "$logs/clean.norm" "$logs/inc.norm" | head -20
      continue
    fi
    if [ "$inc_status" -eq 0 ]; then
      inc_bin=$inc/projects/shibafd/target/shiba/$out/findlite
      clean_bin=$clean/projects/shibafd/target/shiba/$out/findlite
      if ! run_cases "$inc_bin" "$clean_bin" "$logs/cases"; then
        note FAIL "$name $profile" "output differs"
        cat "$logs/cases"
        continue
      fi
    fi
    note PASS "$name $profile inc=$inc_seconds clean=$clean_seconds ratio=$(awk -v i="$inc_seconds" -v c="$clean_seconds" 'BEGIN { if (c > 0) printf "%.2f", i / c; else print "0" }')"
    if [ -s "$logs/inc.err" ]; then
      printf '%s %s: %s\n' "$name" "$profile" "$(grep -m1 'incremental' "$logs/inc.err" || true)" >>"$tmp/stats.txt"
    fi
  done
done <"$root/tests/incremental/edits.txt"

printf '\n%d/%d passed (%s backend for the release profile)\n' "$passed" "$total" "$backend"
if [ -s "$tmp/stats.txt" ]; then
  echo "incremental stats:"
  sed 's/^/  /' "$tmp/stats.txt"
fi
[ "$failed" -eq 0 ]
