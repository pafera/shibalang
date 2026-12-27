//! The CI workflow parses, and runs locally.
//!
//! `.github/workflows/ci.yml` was invalid YAML for its whole life: three
//! `run:` values held a plain scalar with `:: ` in it (`run:: --locked`,
//! `fz_sanitize:: --locked`, `fz_differential:: fz_mutation::`), which libyaml
//! reads as `mapping values are not allowed in this context`. GitHub rejects a
//! workflow file it cannot parse, so no job in it ever ran.
//!
//! A YAML parser is not a dependency of this workspace, so this is the one
//! rule that broke it: a value written as a plain scalar may not contain `: `.

use std::fs;
use std::path::Path;

/// The keys whose value is a scalar this repository writes unquoted.
const SCALAR_KEYS: &[&str] = &["run", "name", "if", "uses", "env"];

#[test]
fn every_workflow_is_parseable() {
    if crate::pool::filtered() {
        return;
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows");
    let mut checked = 0;
    for entry in fs::read_dir(&dir).unwrap_or_else(|why| panic!("{}: {why}", dir.display())) {
        let path = entry.expect("read the directory").path();
        if path
            .extension()
            .is_none_or(|ext| ext != "yml" && ext != "yaml")
        {
            continue;
        }
        checked += 1;
        check(&path);
    }
    assert!(checked > 0, "{} holds no workflow", dir.display());
}

/// Report every plain scalar that YAML would read as a nested mapping.
fn check(path: &Path) {
    let text = fs::read_to_string(path).expect("read the workflow");
    let mut block_indent: Option<usize> = None;
    for (index, line) in text.lines().enumerate() {
        let number = index + 1;
        let trimmed = line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let indent = line.len() - trimmed.len();
        // A sequence entry is `- key: value`; the dash is not part of the key.
        let trimmed = trimmed.strip_prefix("- ").unwrap_or(trimmed);
        // A `run: |` block is literal text: every line of it is data, and a
        // shell `a:: b` inside it is fine.
        if let Some(block) = block_indent {
            if indent > block {
                continue;
            }
            block_indent = None;
        }
        let Some((key, value)) = trimmed.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        if value.starts_with('|') || value.starts_with('>') {
            block_indent = Some(indent);
            continue;
        }
        if !SCALAR_KEYS.contains(&key) || value.is_empty() {
            continue;
        }
        if value.starts_with('"') || value.starts_with('\'') || value.starts_with('[') {
            continue;
        }
        assert!(
            !value.contains(": "),
            "{}:{number}: `{key}` is a plain scalar with `: ` in it, which YAML \
             reads as a mapping; quote the value",
            path.display()
        );
    }
}

/// Steps of a job that `scripts/ci.sh` runs as jobs of their own: a local run
/// wants the fast checks of `test` alone, and `count` without `dist`.
const STEP_JOBS: &[&str] = &["fmt", "clippy", "count"];

/// Local-only jobs: `portspeed`'s wall budget is per host.
const LOCAL_JOBS: &[&str] = &["portspeed"];

/// Every job the workflow defines can be run here, and `scripts/ci.sh` runs
/// nothing the workflow does not have.
///
/// The workflow is the definition; the script is how it is checked before a
/// push. A job added to one and not the other is a gate that only exists on
/// GitHub — which is how all of them existed before v0.6.
#[test]
fn the_local_ci_covers_every_job() {
    if crate::pool::filtered() {
        return;
    }
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workflow = fs::read_to_string(root.join(".github/workflows/ci.yml")).expect("read ci.yml");
    let mut jobs: Vec<String> = Vec::new();
    let mut inside = false;
    for line in workflow.lines() {
        if line == "jobs:" {
            inside = true;
            continue;
        }
        if !inside {
            continue;
        }
        if !line.starts_with("  ") || line.starts_with("   ") || line.trim().is_empty() {
            if !line.trim().is_empty() && !line.starts_with(' ') {
                inside = false;
            }
            continue;
        }
        if let Some(name) = line.trim_end().strip_suffix(':') {
            jobs.push(name.trim().to_string());
        }
    }
    assert!(!jobs.is_empty(), "ci.yml defines no job");

    let script = fs::read_to_string(root.join("scripts/ci.sh")).expect("read scripts/ci.sh");
    let line = script
        .lines()
        .find(|line| line.starts_with("ALL="))
        .expect("scripts/ci.sh lists its jobs in `ALL=`");
    let local: Vec<String> = line
        .trim_start_matches("ALL=")
        .trim_matches('"')
        .split_whitespace()
        .map(str::to_string)
        .collect();
    for job in &jobs {
        assert!(
            local.contains(job),
            "ci.yml has a `{job}` job that `sh scripts/ci.sh {job}` does not run"
        );
    }
    for job in &local {
        assert!(
            jobs.contains(job)
                || STEP_JOBS.contains(&job.as_str())
                || LOCAL_JOBS.contains(&job.as_str()),
            "scripts/ci.sh runs `{job}`, which ci.yml does not define"
        );
    }
}
