#!/bin/sh
# Pack the LLVM that scripts/build-llvm.sh made, for the `llvm-<version>` release
# that scripts/get-llvm.sh downloads from.
#
#   sh scripts/pack-llvm.sh <prefix> <output folder>
#
# For a new LLVM version: run .github/workflows/llvm.yml, attach its files to a
# prerelease named `llvm-<version>` (a full release would become the "latest" one
# that scripts/get.sh installs), and put the checksums in scripts/get-llvm.sh.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
[ $# -eq 2 ] || { echo "usage: pack-llvm.sh <prefix> <output folder>" >&2; exit 1; }
version=$("$1/bin/llvm-config" --version)
triple=$(rustc -vV | sed -n 's/^host: //p')
mkdir -p "$2"
out=$(cd "$2" && pwd)/llvm-$version-$triple.tar.xz
cp "$root/packaging/LLVM-LICENSE.txt" "$1/LICENSE.txt"
# No name of the machine's user in the archive.
if [ "$(uname -s)" = Darwin ]; then
  COPYFILE_DISABLE=1 tar --uid 0 --gid 0 --uname root --gname root -cf - -C "$1" . | xz -T0 -6 >"$out"
else
  tar --owner=root:0 --group=root:0 -cf - -C "$1" . | xz -T0 -6 >"$out"
fi
if command -v sha256sum >/dev/null 2>&1; then sha256sum "$out"; else shasum -a 256 "$out"; fi
