#!/bin/sh
# Smoke-test a packaged compiler the way a fresh machine would use it:
# `new`, `build`, `run`, `test`, against the tarball `package.sh` wrote.
#
#   sh scripts/smoke.sh                     the one tarball in dist/
#   sh scripts/smoke.sh shibalang-x.tar.gz  a named tarball
#   sh scripts/smoke.sh path/to/home        an unpacked layout
set -eu
# pipefail is not POSIX, but dash, bash, zsh and busybox ash all have it.
(set -o pipefail) 2>/dev/null && set -o pipefail

dist=$(cd "$(dirname "$0")/.." && pwd)/dist
home=""
tarball=""
case ${1:-} in
  "") ;;
  *.tar.gz) tarball=$1 ;;
  *) home=$1 ;;
esac
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

if [ -z "$home" ]; then
  if [ -z "$tarball" ]; then
    # Exactly one, never the first of several: a stale tarball left beside the
    # new one would otherwise be the one smoked.
    found=0
    for candidate in "$dist"/shibalang-*.tar.gz; do
      [ -e "$candidate" ] || continue
      found=$((found + 1))
      tarball=$candidate
    done
    if [ "$found" -ne 1 ]; then
      echo "smoke: expected one $dist/shibalang-*.tar.gz, found $found;" \
        "pass the tarball as the argument" >&2
      exit 1
    fi
  fi
  mkdir "$tmp/unpacked"
  tar -xzf "$tarball" -C "$tmp/unpacked"
  home=$(ls -d "$tmp"/unpacked/shibalang-*/ | head -1)
fi

for file in LICENSE RUNTIME-EXCEPTION.md THIRD-PARTY-LICENSES.txt std/NOTICE; do
  [ -s "$home/$file" ] || { echo "smoke: the package has no $file" >&2; exit 1; }
done
grep -q 'Cargo-Bundle' "$home/THIRD-PARTY-LICENSES.txt" ||
  { echo "smoke: the notice of Tauri is not in THIRD-PARTY-LICENSES.txt" >&2; exit 1; }

# The version the tarball names must be the one the binary reports.
expected=$(basename "${tarball:-$home}" | sed -n 's/^shibalang-\([0-9][0-9.]*\)-.*/\1/p')
reported=$("$home/shibac" version | awk '{print $2}')
if [ -n "$expected" ] && [ "$expected" != "$reported" ]; then
  echo "smoke: the package is $expected but shibac reports $reported" >&2
  exit 1
fi

mkdir "$tmp/work"
cd "$tmp/work"
"$home/shibac" new hello
cd hello
"$home/shibac" build
"$home/shibac" run
"$home/shibac" run --release | grep -q "hello, world"
printf '\n#[test]\nfn smoke() {\n    assert(1 + 1 == 2, "sum")\n}\n' >> src/main.shiba
"$home/shibac" test | tee test.out
grep -q "1 passed" test.out
# A panic in a thread must unwind through the packaged runtime.
printf 'fn main() {\n    let failed = std::thread::spawn(fn() { panic("boom") }).join().is_err()\n    println("caught {failed}")\n}\n' > src/main.shiba
"$home/shibac" run 2>/dev/null | grep -q "caught true"
# Every package beside `shibac` can be added by name and checks.
SHIBA_HOME=$tmp/home "$home/shibac" new all
cd all
printf 'fn main() {}\n' > src/main.shiba
# rs_tokio stops a task by unwinding it.
printf '\n[profile.dev]\npanic = "unwind"\n' >> shiba.toml
SHIBA_HOME=$tmp/home "$home/shibac" add http >/dev/null
for index in "$home"/registry/index/*.json; do
  name=$(basename "$index" .json)
  [ "$name" = http ] || echo "$name = \"*\"" >> shiba.toml
done
SHIBA_HOME=$tmp/home "$home/shibac" check
echo "smoke: ok"
