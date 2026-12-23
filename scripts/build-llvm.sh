#!/bin/sh
# Build the static LLVM that the released `shibac` carries inside it, so a user
# needs no LLVM. macOS and Linux; Windows uses LLVM's own archive.
#
#   sh scripts/build-llvm.sh <prefix> [llvm-project-<version>.src.tar.xz]
#   LLVM_SYS_231_PREFIX=<prefix> SHIBA_STATIC_LLVM=1 sh scripts/package.sh
#
# JOBS sets the number of parallel compiles.
set -eu

version=23.1.7
sha=dad1251bcc0b96000c6dc68097b571b7de9794cb77c30c0adbd35d297de6923c
[ $# -ge 1 ] || { echo "usage: build-llvm.sh <prefix> [source tarball]" >&2; exit 1; }
mkdir -p "$1"
prefix=$(cd "$1" && pwd)
if [ "$("$prefix/bin/llvm-config" --version 2>/dev/null)" = "$version" ]; then
  echo "LLVM $version is already in $prefix"
  exit 0
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tarball=${2:-$work/llvm.tar.xz}
[ $# -ge 2 ] || curl -fsSL -o "$tarball" \
  "https://github.com/llvm/llvm-project/releases/download/llvmorg-$version/llvm-project-$version.src.tar.xz"
if command -v sha256sum >/dev/null 2>&1; then
  got=$(sha256sum "$tarball")
else
  got=$(shasum -a 256 "$tarball")
fi
[ "${got%% *}" = "$sha" ] || { echo "build-llvm: wrong checksum for $tarball" >&2; exit 1; }
src=llvm-project-$version.src
tar -xf "$tarball" -C "$work" "$src/llvm" "$src/cmake" "$src/third-party" "$src/libc"

# The targets shiba_codegen_llvm registers, and nothing that needs a library
# the user may not have.
cmake -S "$work/$src/llvm" -B "$work/build" \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="$prefix" \
  -DCMAKE_OSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}" \
  -DLLVM_TARGETS_TO_BUILD="X86;AArch64;ARM;RISCV;WebAssembly" \
  -DLLVM_BUILD_LLVM_DYLIB=OFF \
  -DLLVM_BUILD_TOOLS=OFF \
  -DLLVM_BUILD_UTILS=OFF \
  -DLLVM_INCLUDE_BENCHMARKS=OFF \
  -DLLVM_INCLUDE_EXAMPLES=OFF \
  -DLLVM_INCLUDE_TESTS=OFF \
  -DLLVM_ENABLE_ASSERTIONS=OFF \
  -DLLVM_ENABLE_BINDINGS=OFF \
  -DLLVM_ENABLE_LIBEDIT=OFF \
  -DLLVM_ENABLE_LIBXML2=OFF \
  -DLLVM_ENABLE_LIBFFI=OFF \
  -DLLVM_ENABLE_Z3_SOLVER=OFF \
  -DLLVM_ENABLE_ZLIB=OFF \
  -DLLVM_ENABLE_ZSTD=OFF >"$work/cmake.log" || { tail -40 "$work/cmake.log" >&2; exit 1; }
jobs=${JOBS:-$(getconf _NPROCESSORS_ONLN)}
cmake --build "$work/build" -j "$jobs"
cmake --build "$work/build" -j "$jobs" --target llvm-config
cmake --install "$work/build" >/dev/null
mkdir -p "$prefix/bin"
cp "$work/build/bin/llvm-config" "$prefix/bin/"
"$prefix/bin/llvm-config" --version
