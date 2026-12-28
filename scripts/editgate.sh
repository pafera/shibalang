#!/bin/sh
# Gate the incremental driver on seeded random edits.
#
#   sh scripts/editgate.sh [random_edits.py options]     e.g. --seed 7 --edits 500
#
# Builds this tree's `shibac`, then edits a copy of `tests/incremental/edits`
# (a small package shaped like a real program) 250 times, building after each
# edit under SHIBA_MONO_VERIFY=1: a partial mono that differs from the whole
# one fails the build. Then edits the types of a made-up program, in the package itself and in
# one it depends on, and compares each build with one from nothing.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
# CI sets SHIBA_BUILD_FLAGS=--no-default-features: these are debug builds, which need no LLVM.
# shellcheck disable=SC2086
cargo build --release --locked -p shibac ${SHIBA_BUILD_FLAGS:-} --manifest-path "$root/Cargo.toml"
python3 "$root/tests/incremental/random_edits.py" "$root/target/release/shibac" \
  "$root/tests/incremental/edits" --seed "${SHIBA_EDITS_SEED:-140}" --edits 250 "$@"
for args in "--seed 4 --programs 3" "--seed 21 --programs 2 --dependency" "--seed 1 --opaque"; do
  # shellcheck disable=SC2086
  python3 "$root/tests/incremental/random_types.py" "$root/target/release/shibac" --edits 10 $args
done
