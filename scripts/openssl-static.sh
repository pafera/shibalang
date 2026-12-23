#!/bin/sh
# Build static OpenSSL 3 for <triple> from the pinned source tarball.
#
#   sh scripts/openssl-static.sh <triple> [prefix]   prefix: ~/.cache/shiba/openssl/<triple>
#   sh scripts/openssl-static.sh --self-test         no network, no build
#
# Then: SHIBA_STATIC_C=openssl PKG_CONFIG_PATH=<prefix>/lib/pkgconfig shibac build ...
# Exits 0 at once when <prefix> has lib/libssl.a and lib/pkgconfig/openssl.pc.
# OPENSSL_TARBALL=<file> uses a local copy (still sha256-checked) instead of curl.
# Linux triples are accepted but untested.
set -eu

version=3.5.9
url="https://github.com/openssl/openssl/releases/download/openssl-$version/openssl-$version.tar.gz"
# From the release's openssl-3.5.9.tar.gz.sha256 asset (also matches the download).
sum=603f5602e2eef00d77fbd429d34dcd5822bb301757a1bc9cdb24c670f1eb859a

# Prints the Configure target for a triple; nonzero for an unknown one.
target_for() {
  case $1 in
    x86_64-apple-darwin) echo darwin64-x86_64-cc ;;
    aarch64-apple-darwin) echo darwin64-arm64-cc ;;
    x86_64-unknown-linux-gnu | x86_64-unknown-linux-musl) echo linux-x86_64 ;;
    aarch64-unknown-linux-gnu | aarch64-unknown-linux-musl) echo linux-aarch64 ;;
    *) return 1 ;;
  esac
}

usage() {
  echo "usage: openssl-static.sh <triple> [prefix] | --self-test" >&2
  echo "triples: x86_64-apple-darwin aarch64-apple-darwin x86_64-unknown-linux-{gnu,musl} aarch64-unknown-linux-{gnu,musl}" >&2
}

installed() { [ -f "$1/lib/libssl.a" ] && [ -f "$1/lib/pkgconfig/openssl.pc" ]; }

sha256() {
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$1" | cut -d' ' -f1
  else
    shasum -a 256 "$1" | cut -d' ' -f1
  fi
}

jobs() { getconf _NPROCESSORS_ONLN 2>/dev/null || echo 4; }

build() {
  triple=$1 prefix=$2
  target=$(target_for "$triple")
  parent=$(dirname "$prefix")
  mkdir -p "$parent"
  work=$(mktemp -d "${TMPDIR:-/tmp}/openssl-static.XXXXXX")
  made=0
  [ -e "$prefix" ] || made=1
  # A failed build leaves no half-installed prefix we created.
  trap 'rm -rf "$work"; [ "$made" = 1 ] && ! installed "$prefix" && rm -rf "$prefix"' EXIT
  tarball=${OPENSSL_TARBALL:-}
  if [ -z "$tarball" ]; then
    tarball=$work/openssl-$version.tar.gz
    echo "openssl-static: fetching $url"
    curl -fL --proto '=https' -o "$tarball" "$url"
  fi
  got=$(sha256 "$tarball")
  if [ "$got" != "$sum" ]; then
    echo "openssl-static: checksum mismatch: expected $sum, got $got" >&2
    exit 1
  fi
  mkdir "$work/src"
  tar -xzf "$tarball" -C "$work/src"
  cd "$work/src/openssl-$version"
  echo "openssl-static: $triple -> $target, prefix $prefix"
  ./Configure "$target" no-shared no-tests --prefix="$prefix" --openssldir="$prefix/ssl" --libdir=lib
  make -j"$(jobs)"
  make install_sw
  if ! installed "$prefix"; then
    echo "openssl-static: install left no lib/libssl.a or lib/pkgconfig/openssl.pc in $prefix" >&2
    exit 1
  fi
  echo "openssl-static: installed; use PKG_CONFIG_PATH=$prefix/lib/pkgconfig"
}

self_test() {
  me=$(cd "$(dirname "$0")" && pwd)/$(basename "$0")
  t=$(mktemp -d "${TMPDIR:-/tmp}/openssl-static-test.XXXXXX")
  trap 'rm -rf "$t"' EXIT
  fail() { echo "openssl-static self-test: $*" >&2; exit 1; }
  # no network: curl on PATH is a failing stub
  mkdir "$t/bin"
  printf '#!/bin/sh\necho "curl called" >&2\nexit 9\n' >"$t/bin/curl"
  chmod +x "$t/bin/curl"
  run() { PATH="$t/bin:$PATH" sh "$me" "$@"; }
  run >/dev/null 2>&1 && fail "no args must fail"
  run bogus-triple "$t/p" >/dev/null 2>&1 && fail "unknown triple must fail"
  run x86_64-apple-darwin a b >/dev/null 2>&1 && fail "extra arg must fail"
  [ ! -e "$t/p" ] || fail "unknown triple created the prefix"
  for pair in x86_64-apple-darwin:darwin64-x86_64-cc aarch64-apple-darwin:darwin64-arm64-cc \
    x86_64-unknown-linux-gnu:linux-x86_64 aarch64-unknown-linux-gnu:linux-aarch64 \
    x86_64-unknown-linux-musl:linux-x86_64 aarch64-unknown-linux-musl:linux-aarch64; do
    got=$(run --print-target "${pair%%:*}") || fail "no target for ${pair%%:*}"
    [ "$got" = "${pair#*:}" ] || fail "${pair%%:*}: got $got"
  done
  # idempotent: a complete prefix returns 0 without fetching
  mkdir -p "$t/ok/lib/pkgconfig"
  : >"$t/ok/lib/libssl.a"
  : >"$t/ok/lib/pkgconfig/openssl.pc"
  out=$(run x86_64-apple-darwin "$t/ok" 2>&1) || fail "complete prefix must exit 0: $out"
  case $out in *"already installed"*) ;; *) fail "no 'already installed': $out" ;; esac
  # incomplete prefix is not skipped: a bad tarball is rejected before any build
  mkdir -p "$t/half/lib"
  : >"$t/half/lib/libssl.a"
  echo junk >"$t/junk.tar.gz"
  out=$(OPENSSL_TARBALL="$t/junk.tar.gz" run x86_64-apple-darwin "$t/half" 2>&1) && fail "junk tarball must fail"
  case $out in *"checksum mismatch"*) ;; *) fail "no checksum error: $out" ;; esac
  [ -f "$t/half/lib/libssl.a" ] || fail "prefix we did not create was removed"
  # default prefix
  out=$(HOME=$t/home run --print-prefix x86_64-apple-darwin)
  [ "$out" = "$t/home/.cache/shiba/openssl/x86_64-apple-darwin" ] || fail "default prefix: $out"
  echo "openssl-static self-test: ok"
}

case ${1:-} in
  --self-test) self_test; exit 0 ;;
  --print-target) target_for "${2:-}" || exit 1; exit 0 ;;
  --print-prefix) echo "$HOME/.cache/shiba/openssl/${2:?}"; exit 0 ;;
esac
if [ $# -lt 1 ] || [ $# -gt 2 ]; then usage; exit 2; fi
triple=$1
if ! target_for "$triple" >/dev/null; then
  echo "openssl-static: unknown triple '$triple'" >&2
  usage
  exit 2
fi
prefix=${2:-$HOME/.cache/shiba/openssl/$triple}
if installed "$prefix"; then
  echo "openssl-static: already installed at $prefix"
  exit 0
fi
build "$triple" "$prefix"
