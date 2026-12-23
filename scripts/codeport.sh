#!/bin/sh
# Type-check the port: shibacode, a large shiba program.
#
# A language change that the port no longer compiles is not done. The check is
# alone in a file so a test can run it against a fake tree
# (`crates/shibac/tests/ci_codeport.rs`).
#
#   sh scripts/codeport.sh            the port beside this checkout
#   GATE_PORT=/elsewhere sh scripts/codeport.sh
#   SHIBAC=/path/to/shibac sh scripts/codeport.sh
#
# The port reads its packages from `../shibalang/packages`: the check runs
# in `target/codeport/<key>/shibacode`, whose entries link to the port's and
# whose sibling `shibalang` links to this tree, so a change under `packages/`
# is checked too, not the main checkout's. Its `target/` is its own, kept.
#
# On Windows (scripts/winhost.sh) both are copies, `shibalang` of
# `packages` alone, and the packages' build scripts run without a sandbox: there is none.
#
# A missing port is a skip, not a failure: not every checkout has one.
set -eu

codeport_check() { # codeport_check [port-dir]
  root=${CODEPORT_ROOT:-$(cd "$(dirname "$0")/.." && pwd)}
  main=$(dirname "$(git -C "$root" rev-parse --path-format=absolute --git-common-dir 2>/dev/null || echo "$root/.git")")
  dir=${1:-${GATE_PORT:-$(dirname "$main")/shibacode}}
  if [ ! -f "$dir/shiba.toml" ]; then
    echo "ci: no shibacode at $dir (set GATE_PORT); port check skipped" >&2
    return 0
  fi
  dir=$(cd "$dir" && pwd)
  # One tree per port: parallel runs on different ports do not share one.
  key=$(printf %s "$dir" | cksum | cut -d' ' -f1)
  work=${CARGO_TARGET_DIR:-$root/target}/codeport/$key
  mkdir -p "$work/shibacode"
  # shellcheck source=scripts/winhost.sh
  . "$(cd "$(dirname "$0")" && pwd)/winhost.sh"
  if [ -n "$on_windows" ]; then
    # A fresh copy each time, its `target/` kept, so a file the port dropped is gone here too.
    find "$work/shibacode" -mindepth 1 -maxdepth 1 ! -name target -exec rm -rf {} + || return 1
    rm -rf "$work/shibalang" || return 1
    copy_tree "$dir" "$work/shibacode" || return 1
    if [ -d "$root/packages" ]; then copy_tree "$root" "$work/shibalang" packages || return 1; fi
  else
    ln -sfn "$root" "$work/shibalang"
    rm -f "$work/shibacode/shiba.lock"
    for entry in "$work"/shibacode/* "$work"/shibacode/.[!.]*; do
      [ -L "$entry" ] && rm -f "$entry"
    done
    for entry in "$dir"/* "$dir"/.[!.]*; do
      [ -e "$entry" ] || continue
      case ${entry##*/} in target | .git) continue ;; esac
      # `check` may rewrite the lock: a copy, not the port's own.
      if [ "${entry##*/}" = shiba.lock ]; then
        cp "$entry" "$work/shibacode/shiba.lock" || return 1
        continue
      fi
      ln -s "$entry" "$work/shibacode/${entry##*/}"
    done
  fi
  shibac=${SHIBAC:-${CARGO_TARGET_DIR:-$root/target}/release/shibac}
  tmp=$(mktemp "${TMPDIR:-/tmp}/codeport.XXXXXX")
  # No trap: sourced by ci.sh, it would replace the caller's own.
  # shellcheck disable=SC2086 # $unsandboxed is one flag or nothing
  # It tests the compiler under test, which may predate the port's pin.
  # `check` writes its diagnostics to stdout and only the count to stderr.
  # `check` starts a daemon by default, and a gate must not leave one
  # holding this copy's memory for ten minutes after the temp dir is gone.
  if (cd "$work/shibacode" && SHIBA_DAEMON=0 SHIBA_IGNORE_PIN=1 "$shibac" check $unsandboxed >"$tmp" 2>&1); then
    rm -f "$tmp"
    return 0
  fi
  head -20 "$tmp" >&2
  rm -f "$tmp"
  echo "ci: the port does not type-check" >&2
  return 1
}

# Sourced by `scripts/ci.sh`, run directly by hand and by the test.
case ${0##*/} in
  codeport.sh) codeport_check "$@" ;;
esac
