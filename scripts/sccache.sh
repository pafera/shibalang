# Sourced by ci.sh. When cargo's effective rustc-wrapper is sccache and
# RUSTC_WRAPPER is unset, probe it once; a sandbox that blocks its server or
# cache dir makes every rustc exit 254 (os error 1), so drop it for this run.
sccache_probe() {
  [ -z "${RUSTC_WRAPPER+x}" ] || return 0
  w=${CARGO_BUILD_RUSTC_WRAPPER:-}
  if [ -z "$w" ]; then
    for f in .cargo/config.toml "${CARGO_HOME:-$HOME/.cargo}/config.toml"; do
      [ -f "$f" ] || continue
      w=$(sed -n 's/^[[:space:]]*rustc-wrapper[[:space:]]*=[[:space:]]*"\([^"]*\)".*/\1/p' "$f" | tail -1)
      [ -z "$w" ] || break
    done
  fi
  case ${w##*/} in sccache | sccache.exe) ;; *) return 0 ;; esac
  if why=$("$w" rustc -vV 2>&1 >/dev/null); then
    return 0
  else
    rc=$?
  fi
  why=$(printf '%s' "$why" | head -1)
  RUSTC_WRAPPER=
  export RUSTC_WRAPPER
  echo "ci: sccache unusable here (${why:-exit $rc}); building without it" >&2
}
