//! For every fixture with a certain fix, `shibac fix` leaves a file that
//! parses, adds no error, and a second `fix` changes nothing. In-process.

use crate::pool;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

fn shibac(dir: &Path, args: &[&str]) -> serde_json::Value {
    let args: Vec<&str> = args.iter().copied().chain(["--json"]).collect();
    // One body thread each, as the pool already fills the cores.
    let rendered = shibac::run_in(dir, &args, Some(1)).expect("run in-process");
    let text = stdout(&rendered);
    serde_json::from_str(text.trim()).unwrap_or_else(|why| panic!("{why}: {text}"))
}

/// What the binary would print on stdout.
fn stdout(rendered: &shibac::Rendered) -> String {
    let bytes: Vec<u8> = (rendered.chunks.iter())
        .filter(|(stream, _)| *stream == shibac::Stream::Stdout)
        .flat_map(|(_, bytes)| bytes.iter().copied())
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Error codes of a `--canonical` check, with counts, and whether a certain fix exists.
fn errors(dir: &Path) -> (BTreeMap<String, usize>, bool) {
    let report = shibac(dir, &["check", "--canonical"]);
    let mut codes = BTreeMap::new();
    let mut certain = false;
    for diag in report["diagnostics"].as_array().into_iter().flatten() {
        if diag["severity"] == "error" {
            *codes
                .entry(diag["code"].as_str().unwrap_or("").to_string())
                .or_default() += 1;
        }
        let fixes = diag["fixes"].as_array().cloned().unwrap_or_default();
        certain |= diag["fix"]["confidence"] == "certain"
            || fixes.iter().any(|fix| fix["confidence"] == "certain");
    }
    (codes, certain)
}

fn fixtures() -> Vec<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut files = Vec::new();
    for dir in ["rust_habits", "ui", "run"] {
        let mut names: Vec<PathBuf> = fs::read_dir(root.join(dir))
            .expect("fixture dir")
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.extension().is_some_and(|ext| ext == "shiba"))
            .collect();
        names.sort();
        files.extend(names);
    }
    files
}

/// A package whose `src/main.shiba` is a copy of `file`.
fn package(file: &Path) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    fs::write(
        dir.path().join("shiba.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("manifest");
    fs::create_dir_all(dir.path().join("src")).expect("src");
    fs::copy(file, dir.path().join("src/main.shiba")).expect("copy");
    dir
}

fn check_one(file: &Path, out: &mut Vec<String>) {
    let dir = package(file);
    let main = dir.path().join("src/main.shiba");
    let name = file
        .file_name()
        .expect("name")
        .to_string_lossy()
        .into_owned();
    let (before, certain) = errors(dir.path());
    if !certain {
        return;
    }
    shibac(dir.path(), &["fix"]);
    let (after, _) = errors(dir.path());
    for (code, count) in &after {
        if before.get(code).copied().unwrap_or(0) < *count {
            out.push(format!("{name}: fix added {code}"));
        }
    }
    let fixed = fs::read_to_string(&main).expect("read");
    let again = shibac(dir.path(), &["fix"]);
    if again["data"]["fixes"] != 0 || fs::read_to_string(&main).expect("read") != fixed {
        out.push(format!("{name}: second fix is not a no-op"));
    }
}

pool::shards!(fix_on_every_fixture_adds_no_error_and_settles => fix_settles);

fn fix_settles(shard: usize) {
    let files = pool::shard(fixtures(), shard);
    let failures = Mutex::new(Vec::new());
    pool::for_each(&files, |file| {
        let mut out = Vec::new();
        check_one(file, &mut out);
        failures.lock().expect("lock").extend(out);
    });
    let mut failures = failures.into_inner().expect("lock");
    failures.sort();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// `run_in`'s `check --canonical --json` and `fix --json` print what
/// the binary prints, but for the package's path.
#[test]
fn in_process_json_matches_the_binary() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    // `all_caps_type_names` and `borrow_errors` have certain fixes.
    for name in [
        "ui/borrow_errors",
        "rust_habits/00_hashmap_entry",
        "run/all_caps_type_names",
    ] {
        let file = root.join(name).with_extension("shiba");
        let (ours, theirs) = (package(&file), package(&file));
        let steps: [&[&str]; 4] = [
            &["check", "--canonical", "--json"],
            &["fix", "--json"],
            &["check", "--canonical", "--json"],
            &["fix", "--json"],
        ];
        for args in steps {
            let at = |dir: &tempfile::TempDir, text: String| crate::mask_dir(&text, dir.path());
            let rendered = shibac::run_in(ours.path(), args, Some(1)).expect("run in-process");
            let binary = crate::shibac_cmd()
                .current_dir(theirs.path())
                .args(args)
                .arg("--no-daemon")
                .output()
                .expect("run shibac");
            assert_eq!(
                at(&ours, stdout(&rendered)),
                at(
                    &theirs,
                    String::from_utf8_lossy(&binary.stdout).into_owned()
                ),
                "{name}: {args:?}"
            );
            assert_eq!(
                Some(i32::from(rendered.code)),
                binary.status.code(),
                "{name}: {args:?}"
            );
        }
        assert_eq!(
            fs::read_to_string(ours.path().join("src/main.shiba")).expect("read"),
            fs::read_to_string(theirs.path().join("src/main.shiba")).expect("read"),
            "{name}"
        );
    }
}
