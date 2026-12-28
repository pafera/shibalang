//! A fixture loop on a worker pool, so one test's wall time is not the sum of
//! its fixtures. Shared by `#[path]` with `shibac`'s tests.

// Not every binary that includes this module uses every helper.
#![allow(dead_code)]

use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

/// The fixtures `SHIBA_FIXTURE` selects: every one when it is unset, else, for
/// each comma-separated name, the fixture with that stem, or when no suite has
/// one the fixtures whose stem contains it.
///
/// Matching nothing is an error: a mistyped name that ran 0 of 0 fixtures
/// would read as a green run.
pub fn select(paths: Vec<PathBuf>, wanted: Option<&str>) -> Vec<PathBuf> {
    let Some(wanted) = wanted else {
        return paths;
    };
    let asked = wanted_list(wanted);
    if asked.is_empty() {
        return paths;
    }
    let picked = pick(&paths, &asked);
    if picked.is_empty() {
        let mut closest: Vec<(usize, String)> = paths
            .iter()
            .map(|path| {
                let stem = stem_of(path);
                let near = closeness(&stem, &asked[0]);
                (near, stem)
            })
            .collect();
        closest.sort();
        let names: Vec<String> = closest.into_iter().take(5).map(|(_, stem)| stem).collect();
        panic!("SHIBA_FIXTURE={asked:?} matches no fixture; the closest stems are {names:?}");
    }
    picked
}

/// [`select`] for a suite that owns only some of the fixture
/// directories. A filter naming a fixture another suite owns
/// (`SHIBA_FIXTURE=cfg_expr` while `tests/rust_habits` holds no such stem)
/// selects nothing here, which is no error — the suite that owns it runs it.
/// A filter that names nothing anywhere still panics.
pub fn select_anywhere(paths: Vec<PathBuf>, wanted: Option<&str>) -> Vec<PathBuf> {
    let Some(wanted) = wanted else {
        return paths;
    };
    let asked = wanted_list(wanted);
    if asked.is_empty() {
        return paths;
    }
    let picked = pick(&paths, &asked);
    if !picked.is_empty() || matches_anywhere(wanted) {
        return picked;
    }
    select(paths, Some(wanted))
}

/// Whether `SHIBA_FIXTURE` names fixtures. Tests that do not run the named
/// fixtures (the sweeps over other corpora, `incremental`, ...) return at once
/// then, so the one-fixture loop costs that fixture's run, not the suite's.
pub fn filtered() -> bool {
    std::env::var("SHIBA_FIXTURE").is_ok_and(|wanted| !wanted_list(&wanted).is_empty())
}

/// `wanted`'s comma-separated substrings, trimmed and without the empties.
fn wanted_list(wanted: &str) -> Vec<String> {
    (wanted.split(','))
        .map(str::trim)
        .filter(|one| !one.is_empty())
        .map(str::to_string)
        .collect()
}

fn stem_of(path: &Path) -> String {
    path.file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn pick(paths: &[PathBuf], asked: &[String]) -> Vec<PathBuf> {
    let stems = suite_stems();
    let exact: Vec<bool> = (asked.iter())
        .map(|one| stems.contains(one) || paths.iter().any(|path| stem_of(path) == *one))
        .collect();
    (paths.iter())
        .filter(|path| {
            let stem = stem_of(path);
            (asked.iter().zip(&exact)).any(|(one, &exact)| {
                if exact {
                    stem == *one
                } else {
                    stem.contains(one.as_str())
                }
            })
        })
        .cloned()
        .collect()
}

/// Every fixture stem in `tests/{run,ui,rust_habits}`.
fn suite_stems() -> std::collections::HashSet<String> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    ["run", "ui", "rust_habits"]
        .iter()
        .filter_map(|suite| std::fs::read_dir(root.join(suite)).ok())
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| stem_of(&entry.path()))
        .filter(|stem| !stem.is_empty())
        .collect()
}

/// Whether `wanted` names a fixture stem in any of `tests/{run,ui,rust_habits}`.
pub fn matches_anywhere(wanted: &str) -> bool {
    let stems = suite_stems();
    wanted_list(wanted)
        .iter()
        .any(|one| stems.iter().any(|stem| stem.contains(one.as_str())))
}

/// How close a fixture's stem is to what was asked for: the edit distance to
/// its nearest prefix, so `sync_lok` still suggests `sync_lock_reentry_panics`
/// rather than the shortest stem in the directory.
fn closeness(stem: &str, wanted: &str) -> usize {
    (0..=stem.chars().count())
        .map(|end| distance(wanted, &stem.chars().take(end).collect::<String>()))
        .min()
        .unwrap_or(usize::MAX)
}

/// The edit distance between two names, for the `SHIBA_FIXTURE` message.
fn distance(left: &str, right: &str) -> usize {
    let right: Vec<char> = right.chars().collect();
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (index, ch) in left.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = index + 1;
        for (at, other) in right.iter().enumerate() {
            let above = row[at + 1];
            let cost = usize::from(ch != *other);
            row[at + 1] = (row[at] + 1).min(above + 1).min(diagonal + cost);
            diagonal = above;
        }
    }
    row[right.len()]
}

/// The most threads of one test. `threads-required` in `.config/nextest.toml` says the same.
pub const WORKERS: usize = 4;

/// Calls `each` on every item from up to [`WORKERS`] threads, each with a
/// 256 MiB stack (deeply nested fixtures need it), then panics listing every
/// item that panicked, in item order.
pub fn for_each<T: Sync + std::fmt::Debug>(items: &[T], each: impl Fn(&T) + Sync) {
    let next = AtomicUsize::new(0);
    let failures = Mutex::new(Vec::new());
    // `SHIBA_POOL_TIMES=1`: each item's wall time, slowest first, on stderr.
    let times = Mutex::new(Vec::new());
    let timed = std::env::var_os("SHIBA_POOL_TIMES").is_some();
    let workers = std::thread::available_parallelism().map_or(WORKERS, |n| n.get().min(WORKERS));
    std::thread::scope(|scope| {
        for _ in 0..workers.min(items.len()) {
            std::thread::Builder::new()
                .stack_size(256 << 20)
                .spawn_scoped(scope, || loop {
                    let index = next.fetch_add(1, Ordering::Relaxed);
                    let Some(item) = items.get(index) else {
                        break;
                    };
                    let start = std::time::Instant::now();
                    let result = catch_unwind(AssertUnwindSafe(|| each(item)));
                    if timed {
                        let took = start.elapsed();
                        times
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push((took, index));
                    }
                    if let Err(panic) = result {
                        let message = panic
                            .downcast_ref::<String>()
                            .cloned()
                            .or_else(|| panic.downcast_ref::<&str>().map(ToString::to_string))
                            .unwrap_or_else(|| "a non-string panic".to_string());
                        failures
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .push((index, message));
                    }
                })
                .expect("spawn a worker");
        }
    });
    if timed {
        let mut times = times
            .into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        times.sort_unstable_by(|a, b| b.cmp(a));
        let total: f64 = times.iter().map(|(took, _)| took.as_secs_f64()).sum();
        eprintln!("pool: {} items, {total:.1} s summed", times.len());
        for (took, index) in times {
            eprintln!("pool: {:>8.3} s {:?}", took.as_secs_f64(), items[index]);
        }
    }
    let mut failures = failures
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    failures.sort();
    assert!(
        failures.is_empty(),
        "{} of {} failed:\n{}",
        failures.len(),
        items.len(),
        failures
            .into_iter()
            .map(|(_, message)| message)
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// How many tests a sharded fixture loop is split into.
pub const SHARDS: usize = 4;

/// The items shard `shard` of [`SHARDS`] runs: every `SHARDS`th from `shard`.
pub fn shard<T>(items: Vec<T>, shard: usize) -> Vec<T> {
    items.into_iter().skip(shard).step_by(SHARDS).collect()
}

/// `mod $name` with tests `shard_0` … `shard_3`, each calling `$run(k)`, so the
/// runner spreads one fixture loop over the cores.
#[allow(unused_macros)]
macro_rules! shards {
    ($name:ident => $run:ident) => {
        mod $name {
            #[test]
            fn shard_0() {
                super::$run(0);
            }
            #[test]
            fn shard_1() {
                super::$run(1);
            }
            #[test]
            fn shard_2() {
                super::$run(2);
            }
            #[test]
            fn shard_3() {
                super::$run(3);
            }
        }
    };
}
#[allow(unused_imports)]
pub(crate) use shards;

#[cfg(test)]
mod tests {
    use super::{matches_anywhere, select_anywhere, WORKERS};
    use std::path::{Path, PathBuf};

    /// nextest counts a test as one thread unless told, and starts too many of these at once.
    #[test]
    fn nextest_knows_the_threads_of_each_pool() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
        let config = std::fs::read_to_string(crates.join("../.config/nextest.toml"))
            .expect("the settings of nextest")
            .replace("\r\n", "\n");
        let known: String = (config.split("[[profile.default.overrides]]"))
            .filter(|part| part.contains(&format!("\nthreads-required = {WORKERS}\n")))
            .collect();
        let mut users = 0;
        for tests in ["shiba_driver/tests", "shibac/tests"] {
            for entry in std::fs::read_dir(crates.join(tests)).expect("tests") {
                let path = entry.expect("entry").path();
                if path.extension().is_none_or(|ext| ext != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).expect("a test file");
                if text.contains("    pool::for_each(") {
                    users += 1;
                    let module = path.file_stem().expect("a name").to_string_lossy();
                    assert!(known.contains(&format!("^{module}::")), "{module}");
                }
            }
        }
        assert!(users > 5, "{users}");
    }

    /// A filter naming a fixture another suite owns selects nothing here
    /// and does not panic; one naming nothing anywhere still does.
    #[test]
    fn a_filter_naming_another_suites_fixture_is_no_error() {
        let paths: Vec<PathBuf> = ["82_attribute_forms", "27_mod_tests_super"]
            .iter()
            .map(|stem| PathBuf::from(format!("tests/rust_habits/{stem}.shiba")))
            .collect();
        // `cfg_expr` is a `tests/run` fixture; `tests/rust_habits` has none.
        assert!(matches_anywhere("cfg_expr"));
        assert!(select_anywhere(paths.clone(), Some("cfg_expr")).is_empty());
        // One this suite owns is selected as usual.
        let picked = select_anywhere(paths.clone(), Some("attribute_forms"));
        assert_eq!(picked.len(), 1, "{picked:?}");
        // A name no suite owns is still the panic that lists the closest.
        assert!(!matches_anywhere("cfg_exprr_nope"));
        let miss = std::panic::catch_unwind(|| select_anywhere(paths, Some("cfg_exprr_nope")))
            .expect_err("a name matching nothing anywhere is an error");
        let message = miss.downcast_ref::<String>().cloned().unwrap_or_default();
        assert!(message.contains("matches no fixture"), "{message}");
    }
}
