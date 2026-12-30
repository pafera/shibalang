#!/bin/sh
# Gate the compiler on shibafileserver, the shiba port of PaferaFileServer.
#
#   sh scripts/port.sh [port-dir]     default: $SHIBA_PORT, else ../shibafileserver
#
# Works on a copy, so the port is never written. On the copy: `shibac fix`
# must leave nothing reverted, then the port's own gate set runs — canonical
# form, `check` with no diagnostics, its tests, a release build, and the
# conformance suite against the Rust server when its binary is there.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
port=${1:-${SHIBA_PORT:-$root/../shibafileserver}}
if [ ! -f "$port/shiba.toml" ]; then
  echo "port: no port at $port (set SHIBA_PORT)" >&2
  exit 2
fi
port=$(cd "$port" && pwd)

cargo build --release --locked -p shibac --manifest-path "$root/Cargo.toml"
PATH="$root/target/release:$PATH"
export PATH

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir "$work/p"
# The port names its packages as `../shibalang/packages/<name>`.
ln -s "$root" "$work/shibalang"
(cd "$port" && tar -cf - --exclude ./target --exclude ./.git .) | (cd "$work/p" && tar -xf -)
cd "$work/p"

echo "port: fix"
shibac fix >"$work/fix.out" 2>&1 || { cat "$work/fix.out"; exit 1; }
tail -1 "$work/fix.out"
if grep -q "reverted" "$work/fix.out"; then
  echo "port: shibac fix wrote a rewrite it had to take back" >&2
  grep "reverted" "$work/fix.out" | head -20 >&2
  exit 1
fi
echo "port: fmt --check"
shibac fmt --check
echo "port: check"
SHIBA_DAEMON=0 shibac check --diag json >"$work/check.out" 2>&1 || { cat "$work/check.out"; exit 1; }
if grep -q '"code"' "$work/check.out"; then
  echo "port: diagnostics remain after fix" >&2
  head -20 "$work/check.out" >&2
  exit 1
fi
echo "port: test"
shibac test
echo "port: build --release"
shibac build --release
if [ -f conformance/run.py ]; then
  echo "port: conformance"
  python3 conformance/run.py
fi
echo "port: ok"
