#!/bin/sh
# Gate the compiler and runtime on memory under load.
#
#   sh scripts/loadgate.sh [drive.py options]     e.g. --seconds 60
#
# Builds `bench/loadgate` (a small HTTP server on `std::net::Server`) with
# this tree's `shibac`, drives it with `bench/loadgate/drive.py` (python3, no
# other tool), and fails when its RSS ends over a ceiling or grows between two
# readings. It catches leaks such as an assignment through a reference that does
# not drop the old value, or a large temporary never freed.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
# CI sets SHIBA_BUILD_FLAGS=--no-default-features: these are debug builds, which need no LLVM.
# shellcheck disable=SC2086
cargo build --release --locked -p shibac ${SHIBA_BUILD_FLAGS:-} --manifest-path "$root/Cargo.toml"

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
# A copy, so nothing is built inside the repository.
cp -R "$root/bench/loadgate" "$work/loadgate"
rm -rf "$work/loadgate/target"
(cd "$work/loadgate" && SHIBA_DAEMON=0 "$root/target/release/shibac" build >"$work/build.out" 2>&1) || {
  cat "$work/build.out"
  exit 1
}
python3 "$root/bench/loadgate/drive.py" "$work/loadgate/target/shiba/debug/loadgate" "$@"
