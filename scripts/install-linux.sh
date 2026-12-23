#!/usr/bin/env bash
# Rebuild shibac (release, LLVM) and reinstall it with its runtime and std into ~/bin.
# Wraps scripts/install.sh; adds the Linux checks: LLVM lookup, shared libraries, version.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$SCRIPT_DIR")"
export SHIBA_PREFIX="${SHIBA_PREFIX:-$HOME/bin}"

case "${1:-}" in
    "") ;;
    --cranelift) export SHIBA_ALLOW_CRANELIFT=1 ;;
    -h|--help) echo "usage: install-linux.sh [--cranelift]   (SHIBA_PREFIX=<dir>, default ~/bin; --cranelift builds without LLVM)"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 1 ;;
esac

[[ "$(uname -s)" == Linux ]] || { echo "not Linux; use scripts/install-macos.sh" >&2; exit 1; }
command -v cargo >/dev/null || { echo "no cargo on PATH (install rustup: https://rustup.rs)" >&2; exit 1; }
command -v cc >/dev/null || { echo "no C compiler (cc) on PATH: the runtime needs one (apt install build-essential)" >&2; exit 1; }

# LLVM 23: /usr/lib/llvm-23 (apt llvm-23-dev), Homebrew, or llvm-config on PATH (scripts/llvmprefix.sh).
# shellcheck source=../scripts/llvmprefix.sh
. "$ROOT/scripts/llvmprefix.sh"
if prefix=$(llvm_prefix); then
    export LLVM_SYS_231_PREFIX="$prefix"
elif [[ -z "${SHIBA_ALLOW_CRANELIFT:-}" ]]; then
    echo "no LLVM 23 found: apt install llvm-23-dev (apt.llvm.org), or rerun with --cranelift" >&2
    exit 1
fi

sh "$ROOT/scripts/install.sh"
SHIBAC="$SHIBA_PREFIX/shibac"

if missing=$(ldd "$SHIBAC" 2>/dev/null | grep 'not found'); then
    echo "missing shared libraries: $missing" >&2
    exit 1
fi

want=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n1)
got=$("$SHIBAC" --version)
[[ "$got" == "shibac $want "* ]] || { echo "--version says '$got', Cargo.toml says $want" >&2; exit 1; }
# A running daemon sees the changed binary and restarts itself (crates/shibac/src/daemon.rs STALE).
echo "Installed $SHIBAC ($got)"
