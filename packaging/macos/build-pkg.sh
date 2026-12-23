#!/bin/sh
# Make the macOS installer from the folder `scripts/package.sh` wrote.
#
#   sh packaging/macos/build-pkg.sh dist/shibalang-<version>-aarch64-apple-darwin
#
# It installs into /usr/local/shiba and adds that to every shell's PATH through
# /etc/paths.d. With SHIBA_SIGN_APP and SHIBA_SIGN_PKG (Developer ID Application
# and Installer identities) it is signed, and with SHIBA_NOTARY_PROFILE (a
# `notarytool` keychain profile) notarized too.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
home=$(cd "$1" && pwd)
name=$(basename "$home")
version=$("$home/shibac" version | awk '{print $2}')
out=$(dirname "$home")/$name.pkg
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

mkdir -p "$work/root/usr/local/shiba" "$work/root/etc/paths.d" "$work/resources"
cp -R "$home/." "$work/root/usr/local/shiba/"
echo /usr/local/shiba >"$work/root/etc/paths.d/shiba"
xattr -cr "$work/root"
if [ -n "${SHIBA_SIGN_APP:-}" ]; then
  codesign --force --timestamp --options runtime -s "$SHIBA_SIGN_APP" "$work/root/usr/local/shiba/shibac"
fi

pkgbuild --root "$work/root" --scripts "$here/scripts" --identifier com.pafera.shibalang \
  --version "$version" --install-location / --ownership recommended "$work/shibalang.pkg" >/dev/null
sed "s/@VERSION@/$version/g" "$here/distribution.xml" >"$work/distribution.xml"
sed "s/@VERSION@/$version/g" "$here/welcome.html" >"$work/resources/welcome.html"
cp "$here/conclusion.html" "$work/resources/"
cp "$home/LICENSE" "$work/resources/LICENSE.txt"
set -- --distribution "$work/distribution.xml" --resources "$work/resources" --package-path "$work"
[ -z "${SHIBA_SIGN_PKG:-}" ] || set -- "$@" --sign "$SHIBA_SIGN_PKG" --timestamp
rm -f "$out"
productbuild "$@" "$out" >/dev/null
if [ -n "${SHIBA_NOTARY_PROFILE:-}" ]; then
  xcrun notarytool submit "$out" --keychain-profile "$SHIBA_NOTARY_PROFILE" --wait
  xcrun stapler staple "$out"
fi
(cd "$(dirname "$out")" && shasum -a 256 "$name.pkg" >"$name.pkg.sha256")
echo "$out"
