#!/bin/sh
# Install wasi-sdk-34 into ${SHIBA_HOME:-$HOME/.shiba}/wasi-sdk, where
# `shiba_link::wasi_sdk` looks for it. Exits 0 when it is already there.
#
#   sh scripts/fetch-wasi-sdk.sh
set -eu

version=34
release="https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-$version"
dest="${SHIBA_HOME:-$HOME/.shiba}/wasi-sdk"

if [ -x "$dest/bin/clang" ]; then
  echo "wasi-sdk: already installed at $dest"
  exit 0
fi
if [ -e "$dest" ]; then
  echo "wasi-sdk: $dest exists but has no bin/clang; remove it and rerun" >&2
  exit 1
fi

# SHA-256s from the release's asset digests (GitHub API, wasi-sdk-34).
case $(uname -sm) in
  "Darwin arm64")
    asset="wasi-sdk-$version.0-arm64-macos"
    sum=9c59398106b417f8f14913380fdf0097a8cc0ff4af9eb3ce0065a859e88d49e9 ;;
  "Darwin x86_64")
    asset="wasi-sdk-$version.0-x86_64-macos"
    sum=87d27fa8adc68dee59bfbf2e22a6d34ef717c34d6bf1d8af2a56fc929d9ce0eb ;;
  "Linux x86_64")
    asset="wasi-sdk-$version.0-x86_64-linux"
    sum=b761e3a0721dbae9c09a0059e5fdb2bf917d1b4a8a7b430fb3b5aafb0984b2c4 ;;
  "Linux aarch64" | "Linux arm64")
    asset="wasi-sdk-$version.0-arm64-linux"
    sum=f7e243dff54d60bcc576e94d6166b69f410f2500ae4a9ceef34315be10e77971 ;;
  *)
    echo "wasi-sdk: no wasi-sdk-$version build for $(uname -sm)" >&2
    exit 1 ;;
esac

if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d' ' -f1; }
else
  sha256() { shasum -a 256 "$1" | cut -d' ' -f1; }
fi

parent=$(dirname "$dest")
mkdir -p "$parent"
download=$(mktemp -d)
# Same filesystem as $dest, so the final mv is a rename.
unpack=$(mktemp -d "$parent/.wasi-sdk.XXXXXX")
trap 'rm -rf "$download" "$unpack"' EXIT

archive="$download/$asset.tar.gz"
echo "wasi-sdk: fetching $release/$asset.tar.gz"
curl -fL --proto '=https' -o "$archive" "$release/$asset.tar.gz"

got=$(sha256 "$archive")
if [ "$got" != "$sum" ]; then
  echo "wasi-sdk: checksum mismatch for $asset.tar.gz: expected $sum, got $got" >&2
  exit 1
fi

tar -xzf "$archive" -C "$unpack"
if [ ! -x "$unpack/$asset/bin/clang" ]; then
  echo "wasi-sdk: $asset.tar.gz has no $asset/bin/clang" >&2
  exit 1
fi
mv "$unpack/$asset" "$dest"
echo "wasi-sdk: installed at $dest"
