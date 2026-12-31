#!/bin/sh
# Install the cargo-nextest that CI splits the tests with.
set -eu
version=0.9.154
case $(uname -s) in
  Darwin) file=universal-apple-darwin sha=0418664e66de28e13d9e2cf8c3e0db947b2f59c6d5133c593538aef4e23f4ca8 ;;
  *) file=x86_64-unknown-linux-gnu sha=4168dffaa1d41dd9490c7027e4f59fe654d0a139cebcc96bf418d42c7c4b0e31 ;;
esac
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
curl -fsSL --retry 5 --retry-all-errors -o "$tmp/nextest.tar.gz" \
  "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$version/cargo-nextest-$version-$file.tar.gz"
echo "$sha  $tmp/nextest.tar.gz" | shasum -a 256 -c - >/dev/null
bin=${CARGO_HOME:-$HOME/.cargo}/bin
mkdir -p "$bin"
tar -xzf "$tmp/nextest.tar.gz" -C "$bin"
cargo nextest --version | head -1
