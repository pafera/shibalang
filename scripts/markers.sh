#!/bin/sh
# A bless may add a marker line, but may not lose or move one silently.
#
#   sh scripts/markers.sh <base-rev>      the markers lost since <base-rev>
#   sh scripts/markers.sh <base-rev> -v   ... and those gained
#
# A marker is `(code, text)`: the code it names, and the text of the source
# line it names. Line numbers move on every bless, so only the named line's
# text is compared; a marker that names a different line's text was moved.
set -eu
# The tree to check is the current one: `sh ../wt-x/scripts/markers.sh main` from
# another worktree must read that worktree, not the script's own.
root=$(git rev-parse --show-toplevel 2>/dev/null) ||
  root=$(cd "$(dirname "$0")/.." && pwd)
base=${1:?usage: markers.sh <base-rev> [-v]}
verbose=0
shift
[ "${1:-}" = -v ] && verbose=1
cd "$root"
git rev-parse --verify --quiet "$base^{commit}" >/dev/null || {
  echo "markers: no revision $base" >&2
  exit 2
}
if [ "$(git rev-parse --abbrev-ref HEAD 2>/dev/null)" = main ]; then
  echo "markers: HEAD is main; no bless to check"
  exit 0
fi

# The markers of the fixture on stdin, as `code<TAB>text`, one a line.
marks() {
  awk '
    { lines[NR] = $0 }
    END {
      for (i = 1; i <= NR; i++) {
        at = index(lines[i], "//~")
        if (at == 0) continue
        prefix = substr(lines[i], 1, at - 1)
        rest = substr(lines[i], at + 3)
        sub(/^[ \t]+/, "", rest); sub(/[ \t]+$/, "", rest)
        if (substr(rest, 1, 1) == "^") {
          rest = substr(rest, 2)
          sub(/^[ \t]+/, "", rest); sub(/[ \t]+$/, "", rest)
        }
        # `fix:`/`note:`/`fix-ok` belong to the marker above them.
        if (rest ~ /^(fix:|note:)/ || rest == "fix-ok") continue
        if (rest == "" || rest == "strict") continue
        code = rest; sub(/[ \t].*$/, "", code)
        target = i
        if (match(rest, /[ \t][0-9]+:[0-9]+$/)) {
          target = substr(rest, RSTART + 1, RLENGTH - 1)
          sub(/:.*/, "", target); target += 0
        } else if (prefix ~ /^[ \t]*$/) {
          # A marker alone on its line names the line above it.
          target = i - 1
        }
        text = (target >= 1 && target <= NR) ? lines[target] : ""
        sub(/\/\/~.*/, "", text)
        sub(/^[ \t]+/, "", text); sub(/[ \t]+$/, "", text)
        printf "%s\t%s\n", code, text
      }
    }
  '
}

# Whether `markers-allowed.txt` lists this loss.
allowed() { # <stem> <code> <text>
  [ -f "$root/tests/ui/markers-allowed.txt" ] || return 1
  ALLOW_KEY="$1 $2 $3" awk '
    { sub(/#.*/, "") }
    { line = $0; sub(/^[ \t]+/, "", line); sub(/[ \t]+$/, "", line) }
    line == "" { next }
    line == ENVIRON["ALLOW_KEY"] { found = 1 }
    END { exit !found }
  ' "$root/tests/ui/markers-allowed.txt"
}

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
: >"$tmp/found"
git diff --name-only "$base" -- tests/ui | grep '\.shiba$' >"$tmp/changed" || true
while IFS= read -r path; do
  [ -n "$path" ] || continue
  git show "$base:$path" 2>/dev/null | marks | sort >"$tmp/old" || true
  if [ -f "$path" ]; then
    marks <"$path" | sort >"$tmp/new"
  else
    : >"$tmp/new"
  fi
  stem=$(basename "$path" .shiba)
  comm -23 "$tmp/old" "$tmp/new" >"$tmp/lost" || true
  while IFS= read -r key; do
    [ -n "$key" ] || continue
    code=$(printf '%s' "$key" | cut -f1)
    text=$(printf '%s' "$key" | cut -f2-)
    allowed "$stem" "$code" "$text" && continue
    printf 'markers: %s: lost %s %s\n' "$path" "$code" "$text" >>"$tmp/found"
  done <"$tmp/lost"
  if [ "$verbose" = 1 ]; then
    comm -13 "$tmp/old" "$tmp/new" >"$tmp/gained" || true
    while IFS= read -r key; do
      [ -n "$key" ] || continue
      printf 'markers: %s: gained %s %s\n' \
        "$path" "$(printf '%s' "$key" | cut -f1)" "$(printf '%s' "$key" | cut -f2-)"
    done <"$tmp/gained"
  fi
done <"$tmp/changed"

# A marker lost inside the branch. The loop above compares the base with
# the tree, so a fixture the branch itself added has no base side. A marker a later commit restores is in the tree.
for c in $(git rev-list --reverse "$base"..HEAD 2>/dev/null); do
  short=$(git rev-parse --short "$c")
  git diff --name-only "$c^" "$c" -- tests/ui 2>/dev/null | grep '\.shiba$' >"$tmp/touched" || true
  while IFS= read -r path; do
    [ -n "$path" ] || continue
    git show "$c^:$path" 2>/dev/null | marks | sort >"$tmp/was" || true
    git show "$c:$path" 2>/dev/null | marks | sort >"$tmp/is" || true
    [ -s "$tmp/was" ] || continue
    if [ -f "$path" ]; then marks <"$path" | sort >"$tmp/tree"; else : >"$tmp/tree"; fi
    stem=$(basename "$path" .shiba)
    comm -23 "$tmp/was" "$tmp/is" | while IFS= read -r key; do
      [ -n "$key" ] || continue
      grep -Fqx -- "$key" "$tmp/tree" && continue
      code=$(printf '%s' "$key" | cut -f1); text=$(printf '%s' "$key" | cut -f2-)
      allowed "$stem" "$code" "$text" && continue
      printf 'markers: %s: lost %s %s in %s\n' "$path" "$code" "$text" "$short" >>"$tmp/found"
    done
  done <"$tmp/touched"
done
if [ -s "$tmp/found" ]; then
  # A loss can be reported twice (base-vs-tree, then the commit that made it).
  awk '{ k = $0; sub(/ in [0-9a-f]+$/, "", k); l[k] = $0 } END { for (k in l) print l[k] }' "$tmp/found"
  exit 1
fi
echo "markers: none lost since $base"
