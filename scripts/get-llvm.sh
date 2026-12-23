#!/bin/sh
# Download the static LLVM that scripts/build-llvm.sh compiles in about an hour.
#
#   sh scripts/get-llvm.sh <prefix>
#   LLVM_SYS_231_PREFIX=<prefix> SHIBA_STATIC_LLVM=1 sh scripts/package.sh
set -eu

version=23.1.7
[ $# -eq 1 ] || { echo "usage: get-llvm.sh <prefix>" >&2; exit 1; }
case "$(uname -s)-$(uname -m)" in
  Darwin-arm64) triple=aarch64-apple-darwin sha=180092fa18386071c284d61b320d57dd9d2eac8a82adbcfc6fcdd67a2f37bc7a ;;
  Linux-x86_64) triple=x86_64-unknown-linux-gnu sha=7880e288b4b463089832afac11c4ef7a44e20976313907e34a680f9ddfef6dc2 ;;
  Linux-aarch64) triple=aarch64-unknown-linux-gnu sha=893315f7cbc8df197974af294be22769e7c04671fef26d273c3747e143f94358 ;;
  *) echo "get-llvm: no download for this system; use scripts/build-llvm.sh" >&2; exit 1 ;;
esac

file=$(mktemp)
trap 'rm -f "$file"' EXIT
curl -fsSL --retry 3 -o "$file" \
  "https://github.com/pafera/shibalang/releases/download/llvm-$version/llvm-$version-$triple.tar.xz"
if command -v sha256sum >/dev/null 2>&1; then got=$(sha256sum "$file"); else got=$(shasum -a 256 "$file"); fi
[ "${got%% *}" = "$sha" ] || { echo "get-llvm: wrong checksum for LLVM $version ($triple)" >&2; exit 1; }
mkdir -p "$1"
tar -xJf "$file" -C "$1"
"$1/bin/llvm-config" --version
