#!/bin/sh
# Package the compiler, the C runtime and the standard library into one
# directory a machine can run without a checkout.
#
#   sh scripts/package.sh
#
# The tarball is reproducible: sorted entries, fixed mtime and owner, no gzip
# timestamp. `<name>.tar.gz.sha256` is written beside it.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
triple=$(rustc -vV | sed -n 's/^host: //p')

# The oldest macOS that the runtime, and so a user's programs, must run on.
if [ "$(uname -s)" = Darwin ]; then
  export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
fi

# The build script of shiba_link reports where libshiba_rt.a went.
# With LLVM when one is found: `--release` then uses it.
features=""
if [ -z "${LLVM_SYS_231_PREFIX:-}" ] && command -v brew >/dev/null 2>&1 && [ -d "$(brew --prefix llvm 2>/dev/null)" ]; then
  LLVM_SYS_231_PREFIX=$(brew --prefix llvm)
  export LLVM_SYS_231_PREFIX
fi
if [ -n "${LLVM_SYS_231_PREFIX:-}" ] || command -v llvm-config >/dev/null 2>&1; then
  features="--features llvm"
fi
# `--release` compiles through LLVM, so a tarball built without it
# would ship a compiler that cannot use its own default release backend.
if [ -z "$features" ] && [ -z "${SHIBA_ALLOW_CRANELIFT:-}" ]; then
  echo "package: no LLVM found, so the tarball would have no release backend." >&2
  echo "package: install LLVM 23.1 (brew install llvm@23, or llvm-23-dev) and set" >&2
  echo "package: LLVM_SYS_231_PREFIX; SHIBA_ALLOW_CRANELIFT=1 packages anyway." >&2
  exit 1
fi
# shellcheck disable=SC2086
messages=$(cargo build --release --locked -p shibac $features --message-format=json)
out_dir=$(printf '%s\n' "$messages" |
  grep '"reason":"build-script-executed"' | grep 'shiba_link' |
  sed -n 's/.*"out_dir":"\([^"]*\)".*/\1/p' | tail -1)
archive="$out_dir/libshiba_rt.a"
if [ -z "$out_dir" ] || [ ! -f "$archive" ]; then
  # No report (an old cargo): take the newest archive in the build tree.
  archive=$(ls -t "$root"/target/release/build/shiba_link-*/out/libshiba_rt.a 2>/dev/null | head -1 || true)
fi
if [ -z "$archive" ] || [ ! -f "$archive" ]; then
  echo "libshiba_rt.a was not built" >&2
  exit 1
fi

# A released `shibac` carries LLVM (scripts/build-llvm.sh), so it runs where none is installed.
if [ -n "${SHIBA_STATIC_LLVM:-}" ]; then
  if [ "$(uname -s)" = Darwin ]; then
    foreign=$(otool -L "$root/target/release/shibac" | awk 'NR>1 {print $1}' | grep -v '^/usr/lib/\|^/System/' || true)
  else
    foreign=$(ldd "$root/target/release/shibac" | awk '{print $1}' |
      grep -v 'linux-vdso\|ld-linux\|^lib\(c\|m\|dl\|rt\|pthread\|gcc_s\|stdc++\)\.so' || true)
  fi
  [ -z "$foreign" ] || { echo "package: shibac needs libraries a user may not have:" "$foreign" >&2; exit 1; }
fi

version=$("$root/target/release/shibac" version | awk '{print $2}')
name="shibalang-$version-$triple"
out="$root/dist/$name"

rm -rf "$out"
mkdir -p "$out"
cp "$root/target/release/shibac" "$out/shibac"
cp "$archive" "$out/libshiba_rt.a"
cp -R "$root/std" "$out/std"
rm -rf "${out:?}/std/target"
cp "$root/README.md" "$root/LICENSE" "$root/RUNTIME-EXCEPTION.md" "$out/"
python3 "$root/scripts/third-party.py" "$out/THIRD-PARTY-LICENSES.txt"
{ printf '\nTauri (the installers of shibac bundle)\n\n'; cat "$root/runtime/nsis/NOTICE"; } >>"$out/THIRD-PARTY-LICENSES.txt"
if [ -n "${SHIBA_STATIC_LLVM:-}" ]; then
  { printf '\nLLVM\n\n'; cat "$root/packaging/LLVM-LICENSE.txt"; } >>"$out/THIRD-PARTY-LICENSES.txt"
fi

# The first-party packages ship as a `file://` index beside `shibac`, so a
# package can depend on one by version with no config file and no network.
rm -rf "$root/dist/registry"
for package in "$root"/packages/*/; do
  [ -f "$package/shiba.toml" ] || continue
  (cd "$package" && SHIBA_REGISTRY="file://$root/dist/registry" \
    "$out/shibac" publish >/dev/null)
done
cp -R "$root/dist/registry" "$out/registry"

cd "$root/dist"
# Fixed mtimes, then a sorted file list: bsdtar has no --sort.
find "$name" -exec touch -t 200001010000 {} +
find "$name" | LC_ALL=C sort >"$name.list"
if tar --version 2>/dev/null | grep -q 'GNU tar'; then
  tar --no-recursion --owner=0 --group=0 --numeric-owner -cf - -T "$name.list" | gzip -n >"$name.tar.gz"
else
  tar --no-recursion --uid 0 --gid 0 --uname root --gname root -cf - -T "$name.list" | gzip -n >"$name.tar.gz"
fi
rm -f "$name.list"

if command -v sha256sum >/dev/null 2>&1; then
  sha256sum "$name.tar.gz" >"$name.tar.gz.sha256"
else
  shasum -a 256 "$name.tar.gz" >"$name.tar.gz.sha256"
fi
echo "dist/$name.tar.gz"
