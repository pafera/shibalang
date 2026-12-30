#!/bin/sh
# Run .github/workflows/ci.yml locally, job by job.
#
#   sh scripts/ci.sh                 every job this host can run
#   sh scripts/ci.sh fmt clippy      named jobs only
#   sh scripts/ci.sh --list          the job names
#   sh scripts/ci.sh quick           fmt, clippy and the quick nextest profile:
#                                 for iterating, never part of a full run;
#                                 SHIBA_FIXTURE_CACHE=1 skips a run fixture
#                                 whose backend input passed before
#   sh scripts/ci.sh affected [base] fmt, clippy and the quick tests the files changed
#                                 vs base (default main) can affect; map in
#                                 scripts/affected.py; --print-filter prints the
#                                 selection (files on stdin) and stops; new or
#                                 changed run fixtures also run under node, which
#                                 checks the wasm skip cap
#   sh scripts/ci.sh portcheck       type-check the shibacode port and time its `check`
#   sh scripts/ci.sh audit           `cargo audit` (RUSTSEC); skipped without cargo-audit
#
# Each job runs the same commands as the workflow, with the same environment,
# so a green run here means the workflow's own steps pass — not that GitHub's
# runner behaves the same. What differs, and why:
#
# - the matrix runs one OS per job in CI; here a job runs once, on this host;
# - `llvm` and `dist` install LLVM with apt or `brew install llvm@23`; here the
#   install is skipped when a suitable LLVM is already present, and the job
#   fails when it is not (rather than being quietly skipped);
# - `bench` compares against the base branch; with no base checked out it
#   compares the tree against itself, which validates the harness and the gate
#   at a ratio of about 1.0 rather than measuring a change.
#
# A job whose prerequisite is missing is SKIPPED when no job was named, and a
# FAILURE when it was named: silence is not a pass.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

# A fresh linked worktree starts from an APFS clone of the main checkout's
# target/ (llvm-sys and every dep otherwise rebuild cold); a copy of its own,
# never a shared dir. Any failure falls back to a normal build.
if [ ! -e target ] && [ -z "${CARGO_TARGET_DIR:-}" ] && [ "$(uname)" = Darwin ]; then
  common=$(git rev-parse --path-format=absolute --git-common-dir 2>/dev/null || true)
  if [ -n "$common" ] && [ "$common" != "$(git rev-parse --path-format=absolute --git-dir)" ] \
    && [ -d "$(dirname "$common")/target" ]; then
    if cp -cR "$(dirname "$common")/target" target 2>/dev/null; then
      echo "ci: seeded target/ from $(dirname "$common")/target (APFS clone)"
    else
      rm -rf target
    fi
  fi
fi

. "$root/scripts/sccache.sh"
case ${1:-}:${2:-} in --list:* | affected:--print-filter) ;; *) sccache_probe ;; esac

ALL="fmt clippy test windows test-release sanitize differential leaks load edits probes port portspeed fuzz llvm dist bench count"
# Jobs that run only when named: not CI's.
LOCAL="quick affected portcheck audit"
# A stock Windows has a `python3` that only opens the Store.
python=python3
python3 -c "" >/dev/null 2>&1 || python=python

# On Windows, build `shibac` with the static CRT.
static_crt() {
  case $(uname -s) in MINGW* | MSYS* | CYGWIN*) ;; *) return 0 ;; esac
  # The archive needs the static CRT, as install-windows.ps1 sets it: without it every LLVM
  # build of `shibac` links and then dies with 0xC0000005 in codegen.
  # RUSTFLAGS, when set, hides every other source; a config file may already say it.
  crt='-C target-feature=+crt-static'
  if [ -n "${RUSTFLAGS:-}" ]; then
    case $RUSTFLAGS in *+crt-static*) ;; *) export RUSTFLAGS="$RUSTFLAGS $crt" ;; esac
  elif ! grep -qs 'crt-static' "$root/.cargo/config.toml"; then
    case ${CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS:-} in
      *+crt-static*) ;;
      *) export CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS="${CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS:+$CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_RUSTFLAGS }$crt" ;;
    esac
  fi
}

requested=""
if [ "${1:-}" = affected ]; then
  # Files: stdin with --print-filter, else the diff vs base plus the working tree.
  if [ "${2:-}" = --print-filter ]; then
    exec "$python" scripts/affected.py
  fi
  base=${2:-main}
  for arg in "$@"; do
    if [ "$arg" = --print-differential ]; then print_only=1; fi
  done
  if ! git rev-parse --verify --quiet "$base^{commit}" >/dev/null; then
    echo "ci: no base \`$base\`; name one: sh scripts/ci.sh affected <branch or commit>" >&2
    exit 2
  fi
  files=$({
    git diff --name-only "$base...HEAD"
    git diff --name-only HEAD
    git ls-files --others --exclude-standard
  } | sort -u)
  # The Rust programs this diff adds or edits, which the fixture suites
  # never run through rustc. `scripts/differential.sh` is the only thing that does.
  rust=$(printf '%s\n' "$files" |
    grep -E '^tests/(rust_habits/[^/]+\.shiba|differential/[^/]+\.rs)$' |
    while IFS= read -r f; do [ -e "$f" ] && printf '%s\n' "$f"; done || true)
  if [ -n "${print_only:-}" ]; then
    printf '%s\n' "$rust"
    exit 0
  fi
  # A pass is keyed by the exact tree + base; no key, no caching.
  key=
  if tree=$(sh scripts/treekey.sh 2>/dev/null) && sha=$(git rev-parse --verify --quiet "$base") &&
    [ -n "$tree" ] && [ -n "$sha" ]; then
    key=$tree-$sha
    stamp=$(git rev-parse --git-common-dir)/affected-pass/$key
    if [ -z "${SHIBA_AFFECTED_RERUN:-}" ] && [ -f "$stamp" ]; then
      echo "ci: affected -> already green on this exact tree vs $base ($(cat "$stamp")); SHIBA_AFFECTED_RERUN=1 reruns"
      exit 0
    fi
  fi
  filter=$(printf '%s\n' "$files" | "$python" scripts/affected.py)
  echo "ci: affected -> $filter"
  static_crt
  cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings || exit 1
  sh scripts/markers.sh "$base" || exit 1
  export SHIBA_THREADS="${SHIBA_THREADS:-2}" # as in suite_and_probes
  case $filter in
    NONE) ;;
    ALL) SHIBA_FIXTURE_CACHE=1 cargo nextest run --workspace --profile quick || exit 1 ;;
    *) SHIBA_FIXTURE_CACHE=1 cargo nextest run --workspace --profile quick --no-tests=pass -E "$filter" || exit 1 ;;
  esac
  if [ -n "$rust" ]; then
    echo "ci: affected -> differential: $(printf '%s' "$rust" | tr '\n' ' ')"
    cargo build -p shibac || exit 1
    # shellcheck disable=SC2086
    SHIBAC=${CARGO_TARGET_DIR:-target}/debug/shibac sh scripts/differential.sh $rust || exit 1
  fi
  # New or changed run fixtures under node, and the wasm skip cap.
  wasm=$(printf '%s\n' "$files" | "$python" scripts/affected.py --wasm)
  if [ -n "$wasm" ]; then
    echo "ci: affected -> wasm: $wasm"
    SHIBA_FIXTURE_CACHE=1 SHIBA_FIXTURE="$wasm" cargo nextest run --workspace --profile quick --ignore-default-filter \
      --no-tests=pass -E 'test(every_wasm_fixture)' || exit 1
  fi
  if [ -n "$key" ]; then
    # Stamp only if the tree is still the one that ran.
    if [ "$(sh scripts/treekey.sh 2>/dev/null || true)" = "$tree" ]; then
      mkdir -p "$(dirname "$stamp")" && date +%F >"$stamp" || true
    else
      echo "ci: the tree changed during affected; pass not recorded" >&2
    fi
  fi
  exit 0
fi
for arg in "$@"; do
  case $arg in
    --list | -l)
      echo "$ALL $LOCAL" | tr ' ' '\n'
      exit 0
      ;;
    -h | --help)
      sed -n '2,33p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    -*)
      echo "ci: unknown option $arg" >&2
      exit 2
      ;;
    *) requested="$requested $arg" ;;
  esac
done
if [ -z "$requested" ]; then
  requested=$ALL
  explicit=0
else
  explicit=1
fi
for job in $requested; do
  case " $ALL $LOCAL " in
    *" $job "*) ;;
    *)
      echo "ci: no job named $job (try --list)" >&2
      exit 2
      ;;
  esac
done

# The seed CI derives from the run number. Fixed here, so a local run is
# reproducible; SHIBA_CI_SEED varies it.
seed=${SHIBA_CI_SEED:-1000}

passed=""
failed=""
skipped=""

say() { printf '\n=== %s\n' "$*"; }

record() { # record <status> <job> <why>
  case $1 in
    ok) passed="$passed $2" ;;
    fail) failed="$failed $2" ;;
    skip) skipped="$skipped
$2: $3" ;;
  esac
}

# The version llvm-sys 231.0.2 wants, and no other: a distro LLVM is not it.
have_llvm() {
  prefix=$(llvm_prefix) || return 1
  version=$("$prefix/bin/llvm-config" --version 2>/dev/null) || return 1
  case $version in
    23.1.*) LLVM_PREFIX=$prefix ;;
    *)
      echo "ci: $prefix is LLVM $version; llvm-sys wants 23.1.x" >&2
      return 1
      ;;
  esac
}

use_llvm() {
  have_llvm || return 1
  LLVM_SYS_231_PREFIX=$LLVM_PREFIX
  export LLVM_SYS_231_PREFIX
  if [ "$(uname -s)" = Darwin ]; then
    DYLD_FALLBACK_LIBRARY_PATH="$LLVM_PREFIX/lib${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}"
    export DYLD_FALLBACK_LIBRARY_PATH
    return 0
  fi
  case $(uname -s) in
  MINGW* | MSYS* | CYGWIN*)
    static_crt
    ;;
  *)
    LD_LIBRARY_PATH="$LLVM_PREFIX/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
    export LD_LIBRARY_PATH
    ;;
  esac
}

. "$root/scripts/llvmprefix.sh"

run_job() { # run_job <job>
  # A function called from an `if` condition runs with errexit disabled, and a
  # subshell does not re-enable it — so each job's commands are chained with
  # `&&`. Without that, a failing `clippy` followed by a passing `test` reported
  # the job as a pass, which is the exact bug this script exists to catch.
  case $1 in
    fmt)
      say "fmt"
      cargo fmt --check
      ;;
    clippy)
      say "clippy"
      cargo clippy --workspace --all-targets --no-default-features --locked -- -D warnings
      ;;
    test)
      say "test"
      cargo test --workspace --no-default-features --locked
      ;;
    windows)
      say "windows"
      # CI's `windows` job: no LLVM backend, the `--no-default-features` suite.
      cargo fmt --check &&
        cargo test --workspace --no-default-features --locked
      ;;
    quick)
      say "quick"
      static_crt
      cargo fmt --check &&
        cargo clippy --workspace --all-targets -- -D warnings &&
        SHIBA_FIXTURE_CACHE=1 SHIBA_THREADS="${SHIBA_THREADS:-2}" cargo nextest run --workspace --profile quick
      ;;
    test-release)
      say "test-release"
      cargo test --workspace --release --no-default-features --locked --target-dir target/clif
      ;;
    sanitize)
      say "sanitize"
      # `allocator_may_return_null` makes ASan report a request it cannot
      # satisfy as NULL, the way malloc does, so `alloc_huge_request`'s
      # out-of-memory path is the one exercised instead of an ASan abort.
      SHIBA_SANITIZE=1 ASAN_OPTIONS=detect_leaks=0:allocator_may_return_null=1 \
        cargo test -p shiba_driver --test main run:: --no-default-features --locked &&
        cargo test -p shibac --test main fz_sanitize:: --no-default-features --locked
      ;;
    differential)
      say "differential"
      cargo build -p shibac --no-default-features --locked &&
        DIFF_RELEASE=1 DIFF_BACKEND=cranelift sh scripts/differential.sh
      ;;
    leaks)
      say "leaks"
      # macOS has `leaks`; elsewhere LeakSanitizer looks.
      sanitize=1
      [ "$(uname)" != Darwin ] || sanitize=0
      SHIBA_LEAKS=1 SHIBA_SANITIZE=$sanitize ASAN_OPTIONS=detect_leaks=0:allocator_may_return_null=1 \
        cargo test -p shiba_driver --test main run::every_fixture_prints --no-default-features --locked
      ;;
    load)
      say "load"
      sh scripts/loadgate.sh
      ;;
    edits)
      say "edits"
      sh scripts/editgate.sh &&
        SHIBA_MONO_VERIFY=1 cargo test -p shiba_driver --test main --no-default-features --locked
      ;;
    port)
      say "port ($port_dir)"
      sh scripts/port.sh "$port_dir"
      ;;
    portspeed)
      say "portspeed ($port_dir)"
      sh scripts/portspeed.sh "$port_dir"
      ;;
    fuzz)
      say "fuzz (seed $seed)"
      # `cargo test` takes one filter before `--`; libtest runs every test
      # matching any of the filters after it.
      SHIBA_FUZZ_ITERS=150 SHIBA_FUZZ_SEED="$seed" \
        cargo test -p shiba_driver --test main --no-default-features --locked -- fz_differential:: fz_mutation::
      ;;
    llvm)
      say "llvm (LLVM_SYS_231_PREFIX=$LLVM_SYS_231_PREFIX)"
      cargo clippy -p shiba_codegen_llvm -p shiba_driver -p shibac \
        --features shiba_driver/llvm,shiba_codegen_llvm/llvm,shibac/llvm \
        --all-targets --locked -- -D warnings &&
        # Both backends over every fixture, plus wasm32-wasip1 under node.
        # `shibac` is named because its own llvm-gated tests (the wasm suite
        # under node, three CLI cases) are dead without it.
        cargo test -p shiba_driver -p shiba_codegen_llvm -p shibac \
          --features shiba_driver/llvm,shiba_codegen_llvm/llvm,shibac/llvm --locked &&
        SHIBA_PACKAGES_RELEASE=1 cargo test -p shibac --test main --locked packages::canonical_and_green &&
        cargo build -p shibac --locked &&
        DIFF_RELEASE=1 sh scripts/differential.sh
      ;;
    count)
      say "count (retired instructions, both backends)"
      # Not a threshold: it fails when a runtime benchmark stops building
      # through either backend, and prints the numbers a performance change
      # should quote. macOS only (`/usr/bin/time -l`).
      sh bench/runtime/count.sh
      ;;

    dist)
      say "dist"
      # Named explicitly: `smoke.sh` refuses a `dist/` holding two tarballs, and
      # a local `dist/` accumulates them across runs where a CI runner is clean.
      tarball=$(sh scripts/package.sh) &&
        sh scripts/smoke.sh "$tarball"
      ;;
    bench)
      say "bench"
      bench_ci
      ;;
    probes)
      say "probes"
      cargo build --release --locked -p shibac &&
        sh scripts/probes.sh &&
        "$python" tests/probes/const/run.py target/release/shibac &&
        "$python" tests/probes/idiom/run.py target/release/shibac &&
        "$python" scripts/dropgen.py --shibac target/release/shibac --modes dev,relcl &&
        if git rev-parse --verify --quiet origin/main >/dev/null; then sh scripts/markers.sh origin/main; fi
      ;;
    portcheck)
      say "portcheck"
      cargo build --release --locked -p shibac && sh scripts/codeport.sh && sh scripts/checkspeed.sh
      ;;
    audit)
      say "audit"
      # RustSec advisories against Cargo.lock.
      cargo audit
      ;;
  esac
}

# The workflow builds the base branch in the same job and compares, so a noisy
# runner cannot fail it alone. Locally the base is `origin/main` when it differs
# from HEAD, else the tree itself.
bench_ci() {
  # `if run_job` turns `set -e` off here, so each status is kept.
  failed=0
  base=""
  if [ -n "${SHIBA_CI_BASE:-}" ]; then
    base=$SHIBA_CI_BASE
  elif git rev-parse --verify --quiet origin/main >/dev/null &&
    [ "$(git rev-parse origin/main)" != "$(git rev-parse HEAD)" ]; then
    base=origin/main
  fi
  if [ -n "$base" ]; then
    worktree="${TMPDIR:-/tmp}/shiba-ci-baseline"
    rm -rf "$worktree"
    git worktree add --detach "$worktree" "$base" &&
      ( cd "$worktree" && cargo build --release --locked -p shibac --no-default-features ) &&
      sh bench/run.sh --baseline "$worktree/target/release/shibac" 1.25 || failed=1
    git worktree remove --force "$worktree"
  else
    echo "ci: no base branch differs from HEAD; comparing the tree against itself"
    sh bench/run.sh --baseline "$root/target/clif/release/shibac" 1.25 || failed=1
  fi
  # Absolute, so looser than the local 0.2 s on a slower shared runner.
  sh bench/run.sh --incremental 1.5 || failed=1
  return "$failed"
}

for job in $requested; do
  # The prerequisites CI installs, per job.
  case $job in
    llvm | probes | dist | count | portspeed)
      if ! use_llvm; then
        record skip "$job" "no LLVM 23.1 (set LLVM_SYS_231_PREFIX)"
        [ "$explicit" = 1 ] && { echo "ci: $job needs LLVM 23.1" >&2; exit 1; }
        continue
      fi
      ;;
  esac
  case $job in
    quick)
      if ! cargo nextest --version >/dev/null 2>&1; then
        record skip "$job" "no cargo-nextest (cargo install cargo-nextest)"
        [ "$explicit" = 1 ] && { echo "ci: $job needs cargo-nextest" >&2; exit 1; }
        continue
      fi
      ;;
    audit)
      if ! cargo audit --version >/dev/null 2>&1; then
        echo "ci: audit skipped: cargo-audit not installed (cargo install cargo-audit)"
        record skip "$job" "cargo-audit missing"
        continue
      fi
      ;;
    load | edits)
      if ! command -v python3 >/dev/null 2>&1; then
        record skip "$job" "no python3"
        [ "$explicit" = 1 ] && { echo "ci: $job needs python3" >&2; exit 1; }
        continue
      fi
      ;;
    port | portspeed)
      # CI checks the port out from `vars.SHIBA_PORT_REPO`; here it is a
      # sibling directory, or wherever SHIBA_PORT says.
      port_dir=${SHIBA_PORT:-$root/../shibafileserver}
      if [ ! -f "$port_dir/shiba.toml" ]; then
        record skip "$job" "no port at $port_dir (set SHIBA_PORT)"
        [ "$explicit" = 1 ] && { echo "ci: port needs the port's source" >&2; exit 1; }
        continue
      fi
      ;;
  esac
  case $job in
    llvm)
      if ! command -v node >/dev/null 2>&1; then
        echo "ci: no node, so the wasm fixtures cannot run" >&2
        [ "$explicit" = 1 ] && exit 1
      fi
      if [ ! -x "${SHIBA_HOME:-$HOME/.shiba}/wasi-sdk/bin/clang" ]; then
        echo "ci: no wasi-sdk; run sh scripts/fetch-wasi-sdk.sh for the wasm fixtures" >&2
      fi
      ;;
  esac
  # A failing job stops a full run: CI reports every job, but a local run is
  # for finding the first thing that is wrong.
  if run_job "$job"; then
    record ok "$job"
  else
    record fail "$job"
    break
  fi
done

printf '\n=== summary\n'
for job in $passed; do printf 'pass  %s\n' "$job"; done
for job in $failed; do printf 'FAIL  %s\n' "$job"; done
printf "%s\n" "$skipped" | while IFS= read -r line; do
  if [ -n "$line" ]; then printf 'skip  %s\n' "$line"; fi
done
[ -z "$failed" ]
