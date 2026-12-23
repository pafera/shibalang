#!/bin/sh
# The region probes' disagreeing rows, each listed with its reason.
#
#   sh scripts/probes.sh            compare with tests/probes/region/allowed.txt
#   sh scripts/probes.sh --bless    delete the rows that now agree
#
# A count cannot tell a fixed row from a new hole,
# so the check is on the row set, not on two counts. `ratchet.txt`
# keeps `rows=` alone.
#
# `PROBES_DIR` names another probe directory, so a test can use a fake `run.py`
# that prints a fixed table.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
. "$root/scripts/winhost.sh"
python=$(find_python)
shibac=${SHIBAC:-${CARGO_TARGET_DIR:-$root/target}/release/shibac}
dir=${PROBES_DIR:-$root/tests/probes/region}
out=$(mktemp)
trap 'rm -f "$out" "$out.disagree" "$out.allowed" "$out.crlf"' EXIT
if [ -n "$on_windows" ]; then
  # UTF-8 sources whatever the code page; text-mode stdout ends lines in CRLF.
  (cd "$dir" && SHIBA_DAEMON=0 PYTHONUTF8=1 "$python" run.py "cur=$(cygpath -w "$shibac")") >"$out.crlf"
  tr -d '\r' <"$out.crlf" >"$out"
  rm -f "$out.crlf"
else
  (cd "$dir" && SHIBA_DAEMON=0 "$python" run.py "cur=$shibac") >"$out"
fi
rows=$(awk 'END { print NR - 1 }' "$out")
# A crash is not a rejection. The program's own exit code is what the
# soundness verdict rests on, so a killed or aborted run proves nothing.
crash=$(awk -F'\t' 'NR > 1 && $3 == "crash" { n++ } END { print n + 0 }' "$out")
if [ "$crash" != 0 ]; then
  echo "probes: $crash crashed" >&2
  exit 1
fi
echo "probes: rows=$rows"
want=$(sed -n 's/^rows=//p' "$dir/ratchet.txt")
if [ -z "$want" ]; then
  echo "probes: $dir/ratchet.txt has no rows=" >&2
  exit 1
fi
[ "$rows" -ge "$want" ] || { echo "probes: fewer programs than $want" >&2; exit 1; }

# A disagreeing row: unsound with verdict `ok`, or sound with any other verdict.
awk -F'\t' 'NR > 1 && (($2 == "unsound" && $3 == "ok") || ($2 == "sound" && $3 != "ok")) {
  print $1 "\t" $2 "\t" $3
}' "$out" >"$out.disagree"
# The list, without comments and without the reason column.
awk -F'\t' '/^[ \t]*#/ || NF < 2 { next } { print $1 "\t" $2 }' \
  "$dir/allowed.txt" >"$out.allowed"

bad=0
new=0
# Listed but no longer disagreeing: the list must stay exact.
while IFS="	" read -r program label; do
  [ -n "$program" ] || continue
  awk -F'\t' -v p="$program" -v l="$label" '$1 == p && $2 == l { found = 1 } END { exit !found }' \
    "$out.disagree" ||
    {
      echo "probes: fixed $program; delete it from allowed.txt" >&2
      bad=1
    }
done <"$out.allowed"
# Disagreeing but not listed: a new hole, or a regression.
while IFS="	" read -r program label verdict; do
  [ -n "$program" ] || continue
  awk -F'\t' -v p="$program" -v l="$label" '$1 == p && $2 == l { found = 1 } END { exit !found }' \
    "$out.allowed" ||
    {
      echo "probes: new $program $label $verdict" >&2
      bad=1
      new=1
    }
done <"$out.disagree"

if [ "${1:-}" = --bless ]; then
  # Delete the rows that now agree; never add one.
  keep=$(mktemp)
  trap 'rm -f "$out" "$out.disagree" "$out.allowed" "$out.crlf" "$keep"' EXIT
  while IFS= read -r line; do
    case $line in
      '#'* | '')
        printf '%s\n' "$line" >>"$keep"
        continue
        ;;
    esac
    program=$(printf '%s' "$line" | cut -f1)
    label=$(printf '%s' "$line" | cut -f2)
    [ -n "$program" ] || { printf '%s\n' "$line" >>"$keep"; continue; }
    if awk -F'\t' -v p="$program" -v l="$label" '$1 == p && $2 == l { found = 1 } END { exit !found }' \
      "$out.disagree"; then
      printf '%s\n' "$line" >>"$keep"
    else
      echo "probes: bless dropped $program" >&2
    fi
  done <"$dir/allowed.txt"
  cat "$keep" >"$dir/allowed.txt"
  # Deleting the fixed rows is all a bless may do, so a row it did not
  # know about is still a hole: exit non-zero and leave it unlisted.
  exit "$new"
fi
exit "$bad"
