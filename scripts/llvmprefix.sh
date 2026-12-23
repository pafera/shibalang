# Find the LLVM that is already here; sourced by scripts/ci.sh.
# Run directly it prints the prefix:
#   LLVM_SYS_231_PREFIX=$(sh scripts/llvmprefix.sh) cargo build --release -p shibac
# `brew install llvm@23` and `llvm-23-dev` are one thing CI does and this does
# not: finding the LLVM that is already here.
llvm_prefix() {
  if [ -n "${LLVM_SYS_231_PREFIX:-}" ]; then
    printf '%s' "$LLVM_SYS_231_PREFIX"
    return 0
  fi
  for candidate in /usr/lib/llvm-23 \
    "$(brew --prefix llvm@23 2>/dev/null || true)" \
    "$(brew --prefix llvm 2>/dev/null || true)"; do
    [ -n "$candidate" ] || continue
    if [ -x "$candidate/bin/llvm-config" ]; then
      printf '%s' "$candidate"
      return 0
    fi
  done
  # Arch/Manjaro and Fedora install LLVM straight into /usr: take the
  # llvm-config on PATH, but only if it is LLVM 23.
  if command -v llvm-config >/dev/null 2>&1; then
    case $(llvm-config --version 2>/dev/null) in
      23.*)
        llvm-config --prefix
        return 0
        ;;
    esac
  fi
  return 1
}

case ${0##*/} in llvmprefix.sh) llvm_prefix || { echo "llvmprefix: no LLVM found" >&2; exit 1; } ;; esac
