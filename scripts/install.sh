#!/bin/sh
# Build the release compiler and install it with its runtime and std beside it,
# so the install survives `cargo clean`.
#
#   sh scripts/install.sh            # into ~/bin
#   SHIBA_PREFIX=/opt/bin sh scripts/install.sh
#
# Layout: $SHIBA_PREFIX/{shibac, libshiba_rt.a, libshiba_rt_san.a, std/}.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
prefix=${SHIBA_PREFIX:-$HOME/bin}

# Uncommitted compiler/std edits would install unreviewed work.
if [ -z "${SHIBA_INSTALL_DIRTY:-}" ] && [ -e "$root/.git" ]; then
  dirty=$(cd "$root" && git status --porcelain --untracked-files=no -- crates std runtime scripts Cargo.toml Cargo.lock 2>/dev/null || true)
  if [ -n "$dirty" ]; then
    printf 'install: uncommitted changes would be installed:\n%s\ncommit or stash them, or set SHIBA_INSTALL_DIRTY=1.\n' "$dirty" >&2
    exit 1
  fi
fi

# Windows has its own installer (shibac.exe may be running, LLVM needs the static CRT).
case $(uname -s) in
  MINGW* | MSYS* | CYGWIN*)
    # It builds into and copies from this tree's own target/.
    unset CARGO_TARGET_DIR
    cd "$root"
    exec pwsh -NoProfile -File "$(cygpath -w "$root/scripts/install-windows.ps1")" -NoPath
    ;;
esac

# LLVM as in scripts/package.sh: `--release` needs it.
features=""
if [ -z "${LLVM_SYS_231_PREFIX:-}" ] && command -v brew >/dev/null 2>&1 && [ -d "$(brew --prefix llvm 2>/dev/null)" ]; then
  LLVM_SYS_231_PREFIX=$(brew --prefix llvm)
  export LLVM_SYS_231_PREFIX
fi
if [ -n "${LLVM_SYS_231_PREFIX:-}" ] || command -v llvm-config >/dev/null 2>&1; then
  features="--features llvm"
fi
if [ -z "$features" ] && [ -z "${SHIBA_ALLOW_CRANELIFT:-}" ]; then
  echo "install: no LLVM found; install LLVM 23.1 or set SHIBA_ALLOW_CRANELIFT=1." >&2
  exit 1
fi
# shellcheck disable=SC2086
messages=$(cd "$root" && cargo build --release -p shibac $features --message-format=json)
out_dir=$(printf '%s\n' "$messages" |
  grep '"reason":"build-script-executed"' | grep 'shiba_link' |
  sed -n 's/.*"out_dir":"\([^"]*\)".*/\1/p' | tail -1)
if [ -z "$out_dir" ] || [ ! -f "$out_dir/libshiba_rt.a" ]; then
  out_dir=$(dirname "$(ls -t "$root"/target/release/build/shiba_link-*/out/libshiba_rt.a 2>/dev/null | head -1)")
fi
[ -f "$out_dir/libshiba_rt.a" ] || { echo "install: libshiba_rt.a was not built" >&2; exit 1; }

mkdir -p "$prefix"
stage=$(mktemp -d "$prefix/.shibac-install.XXXXXX")
trap 'rm -rf "$stage"' EXIT
cp "$root/target/release/shibac" "$stage/shibac"
cp "$out_dir/libshiba_rt.a" "$stage/libshiba_rt.a"
[ -f "$out_dir/libshiba_rt_san.a" ] && cp "$out_dir/libshiba_rt_san.a" "$stage/libshiba_rt_san.a"
cp -R "$root/std" "$stage/std"
rm -rf "${stage:?}/std/target"
cp "$root/LICENSE" "$root/RUNTIME-EXCEPTION.md" "$stage/std/"

# Rename into place: a running session never sees a half-written file, and an
# old symlink is replaced rather than written through.
for f in libshiba_rt.a libshiba_rt_san.a shibac; do
  [ -e "$stage/$f" ] && mv -f "$stage/$f" "$prefix/$f"
done
rm -rf "$prefix/std.old"
[ -e "$prefix/std" ] && mv "$prefix/std" "$prefix/std.old"
mv "$stage/std" "$prefix/std"
rm -rf "$prefix/std.old"

"$prefix/shibac" --version
