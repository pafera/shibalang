//! Comparing two runs.
//!
//! The same code gives different answers from run to run, and the first-try rate
//! can move by more than ten points. So two runs are comparable only when they
//! used the same number of seeds, and that number must be large enough to show
//! a difference.

use std::fs;
use std::path::Path;

use serde_json::Value;

/// A comparison that cannot be made.
#[derive(Debug)]
pub struct Error(pub String);

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

/// One run's `report.json`, as far as a comparison needs it.
struct Run {
    id: String,
    seeds: usize,
    metrics: Value,
}

fn read(path: &Path) -> Result<Run, Error> {
    let text =
        fs::read_to_string(path).map_err(|why| Error(format!("{}: {why}", path.display())))?;
    let value: Value =
        serde_json::from_str(&text).map_err(|why| Error(format!("{}: {why}", path.display())))?;
    Ok(Run {
        id: value["run_id"].as_str().unwrap_or_default().to_string(),
        seeds: value["seeds"].as_u64().unwrap_or(1) as usize,
        metrics: value["metrics"].clone(),
    })
}

/// The two runs side by side, or the reason they cannot be compared.
///
/// # Errors
///
/// A `report.json` that cannot be read, or two runs with different seed counts.
pub fn compare(a: &Path, b: &Path) -> Result<String, Error> {
    let (a, b) = (read(a)?, read(b)?);
    if a.seeds != b.seeds {
        return Err(Error(format!(
            "{} ran {} seed(s) and {} ran {}: their rates measure different noise",
            a.id, a.seeds, b.id, b.seeds
        )));
    }
    let empty = serde_json::Map::new();
    let (am, bm) = (
        a.metrics.as_object().unwrap_or(&empty),
        b.metrics.as_object().unwrap_or(&empty),
    );
    let mut langs: Vec<&str> = am.keys().chain(bm.keys()).map(String::as_str).collect();
    langs.sort_unstable();
    langs.dedup();
    let percent = |metrics: &serde_json::Map<String, Value>, lang: &str, key: &str| {
        metrics.get(lang).map_or_else(
            || "-".to_string(),
            |value| format!("{:.1}%", 100.0 * value[key].as_f64().unwrap_or(0.0)),
        )
    };
    let mut out = format!(
        "seeds: {} (a difference smaller than the spread is not a result)\n\n\
         | lang | {} first-try | {} first-try | {} final | {} final |\n\
         |---|---:|---:|---:|---:|\n",
        a.seeds, a.id, b.id, a.id, b.id
    );
    for lang in langs {
        out += &format!(
            "| {lang} | {} | {} | {} | {} |\n",
            percent(am, lang, "first_try_pass_rate"),
            percent(bm, lang, "first_try_pass_rate"),
            percent(am, lang, "final_pass_rate"),
            percent(bm, lang, "final_pass_rate"),
        );
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(dir: &Path, name: &str, seeds: usize, rate: f64) -> std::path::PathBuf {
        let path = dir.join(name);
        let json = serde_json::json!({
            "run_id": name,
            "seeds": seeds,
            "metrics": { "shiba": { "first_try_pass_rate": rate, "final_pass_rate": 1.0 } },
        });
        fs::write(&path, json.to_string()).expect("write");
        path
    }

    #[test]
    fn runs_with_different_seed_counts_are_refused() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = report(dir.path(), "a.json", 3, 0.9);
        let b = report(dir.path(), "b.json", 5, 0.9);
        let error = compare(&a, &b).expect_err("must refuse");
        assert!(error.0.contains("different noise"), "{error}");
    }

    #[test]
    fn runs_with_the_same_seed_count_are_tabulated() {
        let dir = tempfile::tempdir().expect("tempdir");
        let a = report(dir.path(), "a.json", 5, 0.5);
        let b = report(dir.path(), "b.json", 5, 0.9);
        let table = compare(&a, &b).expect("comparable");
        assert!(table.contains("50.0%"), "{table}");
        assert!(table.contains("90.0%"), "{table}");
    }
}
