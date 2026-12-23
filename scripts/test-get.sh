#!/bin/sh
# Test scripts/get.sh against the tarball scripts/package.sh wrote.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
tarball=$(ls "$root"/dist/shibalang-*.tar.gz)
version=$(basename "$tarball" | sed 's/^shibalang-\([0-9.]*\)-.*/\1/')
fail() { echo "test-get: $*" >&2; exit 1; }
get() {
  env HOME="$tmp/home" SHELL=/bin/bash SHIBA_VERSION="$version" SHIBA_INSTALL="${dest:-}" \
    SHIBA_BASE_URL="file://${base:-$root/dist}" sh "$root/scripts/get.sh"
}
mkdir "$tmp/home"

get
"$tmp/home/.shiba/bin/shibac" version
[ "$(cat "$tmp"/home/.bash* | grep -c 'export PATH')" = 1 ] || fail "PATH was not set"
# Again: it replaces the install, and leaves one PATH line and no leftovers.
touch "$tmp/home/.shiba/bin/stale"
get >/dev/null
[ ! -e "$tmp/home/.shiba/bin/stale" ] || fail "the old install was not replaced"
[ "$(cat "$tmp"/home/.bash* | grep -c 'export PATH')" = 1 ] || fail "PATH was set twice"
[ -z "$(find "$tmp/home/.shiba" -maxdepth 1 -name '.shiba-install*')" ] || fail "left its work folder"

# A folder that is someone else's is not touched.
mkdir "$tmp/mine"
echo keep >"$tmp/mine/file"
if (dest=$tmp/mine; get) >/dev/null 2>&1; then fail "replaced a folder that is not an install"; fi
[ "$(cat "$tmp/mine/file")" = keep ] || fail "changed a folder that is not an install"

# A damaged download is refused, and the install stays.
mkdir "$tmp/bad"
cp "$root"/dist/shibalang-*.tar.gz.sha256 "$tmp/bad/"
{ cat "$tarball"; echo x; } >"$tmp/bad/$(basename "$tarball")"
if (base=$tmp/bad; get) >/dev/null 2>&1; then fail "took a damaged download"; fi
"$tmp/home/.shiba/bin/shibac" version >/dev/null || fail "lost the install"
echo "test-get: ok"
