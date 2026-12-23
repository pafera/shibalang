# What the gate scripts need on Git Bash, where `ln -s` deep-copies or fails, there is no
# build-script sandbox, `python3` may be the Microsoft Store stub and `/usr/bin/time` is absent.
# Sourced by codeport.sh, checkspeed.sh and probes.sh. Elsewhere `on_windows` is empty and nothing changes.
case $(uname -s 2>/dev/null) in
  MINGW* | MSYS* | CYGWIN*) on_windows=1 ;;
  *) on_windows= ;;
esac

# The flag `shibac check` needs for a package with a `build.shiba`: Windows has neither `sandbox-exec`
# nor `bwrap`, so it refuses (E1014). Only there: a Unix host without a sandbox still fails.
unsandboxed=${on_windows:+--allow-unsandboxed-build}

# A python that runs: `python3`, else on Windows `python`.
find_python() {
  for py in python3 ${on_windows:+python}; do
    if "$py" -c 'import sys; sys.exit(sys.version_info[0] != 3)' >/dev/null 2>&1; then
      printf '%s\n' "$py"
      return 0
    fi
  done
  echo "no working python3" >&2
  return 1
}

# copy_tree <dir> <dest> [path]: the files of <dir> (or of <dir>/<path>), ignored ones and the top-level `target`
# left out, at <dest>.
# A copy, not a junction: what later deletes the scratch tree (`git worktree remove`) may follow one
# into the source.
copy_tree() {
  mkdir -p "$2" || return 1
  # Git Bash's tar does not open a directory spelled `C:\x/y`; `pwd` gives `/c/x/y`.
  set -- "$(cd "$1" && pwd)" "$(cd "$2" && pwd)" "${3:-.}"
  [ -n "$1" ] && [ -n "$2" ] || return 1
  if [ -e "$1/.git" ]; then
    # Only names that exist: a deleted file is still in the index.
    (cd "$1" && git -c core.quotepath=false ls-files -co --exclude-standard -- "$3" ':!/target' |
      while IFS= read -r f; do if [ -e "$f" ]; then printf '%s\n' "$f"; fi; done) >"$2/.copy-list" || return 1
  else
    (cd "$1" && find "$3" \( -path ./target -o -path ./.git \) -prune -o -type f -print) >"$2/.copy-list" || return 1
  fi
  tar --force-local -cf "$2/.copy.tar" -C "$1" --verbatim-files-from -T "$2/.copy-list" && tar --force-local -xf "$2/.copy.tar" -C "$2" || return 1
  rm -f "$2/.copy.tar" "$2/.copy-list"
}
