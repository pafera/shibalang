#!/bin/sh
# Compare the runtime benchmarks of two compilers, as before a release:
#
#   sh bench/runtime/compare.sh OLD_SHIBAC [NEW_SHIBAC]
#
# Each program runs as one benchmark: `shibac bench --save` by the old compiler, then
# `--compare --across-compilers` by the new one. Fails when a program runs more
# instructions or allocates more often than LIMIT percent (5) allows. Both compilers must
# know these options, so 0.2.7 is the first that others can be compared with.
# BACKEND=cranelift is for a `shibac` built without LLVM.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
old=${1:?"usage: sh bench/runtime/compare.sh OLD_SHIBAC [NEW_SHIBAC]"}
new=${2:-$root/target/release/shibac}
# Each runs in another folder.
whole() {
  found=$(command -v "$1") || { echo "no compiler $1" >&2; exit 1; }
  echo "$(cd "$(dirname "$found")" && pwd)/$(basename "$found")"
}
old=$(whole "$old")
new=$(whole "$new")
work="$root/target/bench-compare"
over=""
broken=""
for program in "$root"/bench/runtime/*/main.shiba; do
  name=$(basename "$(dirname "$program")")
  dir="$work/$name"
  mkdir -p "$dir/src"
  printf '[package]\nname = "%s"\nversion = "0.1.0"\n\n[profile.release]\nbackend = "%s"\n' \
    "$name" "${BACKEND:-llvm}" > "$dir/shiba.toml"
  cp "$program" "$dir/src/main.shiba"
  printf '\n#[bench]\nfn whole(b: &mut Bencher) {\n    b.iter(main)\n}\n' >> "$dir/src/main.shiba"
  # One of an earlier call, should the old compiler save none.
  rm -f "$dir/target/bench/$name/old.json"
  (cd "$dir" && SHIBA_DAEMON=0 "$old" bench --save old) > "$dir/old.log" 2>&1 || {
    cat "$dir/old.log" >&2
    echo "$name: the old compiler failed" >&2
    broken="$broken $name"
    continue
  }
  code=0
  (cd "$dir" && SHIBA_DAEMON=0 "$new" bench --compare old --across-compilers \
    --limit "${LIMIT:-5}") > "$dir/new.log" 2>&1 || code=$?
  row=$(grep "^  $name::whole: " "$dir/new.log") || {
    cat "$dir/new.log" >&2
    echo "$name: no comparison" >&2
    broken="$broken $name"
    continue
  }
  echo "$row"
  [ "$code" = 0 ] || over="$over $name"
done
[ -z "$over" ] || echo "above the limit or not wholly compared:$over" >&2
[ -z "$broken" ] || echo "not compared:$broken" >&2
[ -z "$over$broken" ]
