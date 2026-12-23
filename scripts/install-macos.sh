#!/usr/bin/env bash
# Rebuild shibac (release, LLVM) and reinstall it with its runtime and std into ~/bin.
# Wraps scripts/install.sh; adds the macOS checks: LLVM lookup, code signing, linked dylibs, version.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(dirname "$SCRIPT_DIR")"
export SHIBA_PREFIX="${SHIBA_PREFIX:-$HOME/bin}"

case "${1:-}" in
    "") ;;
    --cranelift) export SHIBA_ALLOW_CRANELIFT=1 ;;
    -h|--help) echo "usage: install-macos.sh [--cranelift]   (SHIBA_PREFIX=<dir>, default ~/bin; --cranelift builds without LLVM)"; exit 0 ;;
    *) echo "unknown arg: $1" >&2; exit 1 ;;
esac

[[ "$(uname -s)" == Darwin ]] || { echo "not macOS; use scripts/install-linux.sh" >&2; exit 1; }
command -v cargo >/dev/null || { echo "no cargo on PATH (install rustup: https://rustup.rs)" >&2; exit 1; }

# LLVM 23: llvm@23 or llvm from Homebrew (scripts/llvmprefix.sh).
# shellcheck source=../scripts/llvmprefix.sh
. "$ROOT/scripts/llvmprefix.sh"
if prefix=$(llvm_prefix); then
    export LLVM_SYS_231_PREFIX="$prefix"
elif [[ -z "${SHIBA_ALLOW_CRANELIFT:-}" ]]; then
    echo "no LLVM 23 found: brew install llvm@23 (or rerun with --cranelift)" >&2
    exit 1
fi

sh "$ROOT/scripts/install.sh"
SHIBAC="$SHIBA_PREFIX/shibac"

# CODESIGN_IDENTITY names a keychain identity; it keeps Gatekeeper verdicts across rebuilds. Default: ad hoc.
CODESIGN_IDENTITY="${CODESIGN_IDENTITY:--}"
if security find-identity -p codesigning 2>/dev/null | grep -F "\"${CODESIGN_IDENTITY}\"" >/dev/null; then
    IDENTITY="$CODESIGN_IDENTITY"
else
    IDENTITY="-"
    echo "Code-signing identity '$CODESIGN_IDENTITY' not in the keychain; signing ad-hoc." >&2
fi
codesign -f -s "$IDENTITY" "$SHIBAC"

# Non-system dylibs (Homebrew LLVM, zstd) must exist at their linked paths.
missing=$(otool -L "$SHIBAC" | awk 'NR>1 {print $1}' | grep -v '^/usr/lib/\|^/System/' \
    | while read -r lib; do [[ -e "$lib" ]] || echo "$lib"; done)
[[ -z "$missing" ]] || { echo "missing dylib(s) shibac links: $missing (brew install llvm@23)" >&2; exit 1; }

want=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -n1)
got=$("$SHIBAC" --version)
[[ "$got" == "shibac $want "* ]] || { echo "--version says '$got', Cargo.toml says $want" >&2; exit 1; }
# A running daemon sees the changed binary and restarts itself (crates/shibac/src/daemon.rs STALE).
echo "Installed $SHIBAC ($got)"
