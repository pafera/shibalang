//! Metrics per language and the `report.json` / `report.md` writers.

use std::fmt::Write as _;
use std::time::Duration;

use serde_json::{json, Value};

use crate::prompt::ContextKind;
use crate::run::{Kind, TaskResult};
use crate::task::Lang;

#[derive(Debug, Clone, PartialEq)]
pub struct Metrics {
    pub lang: Lang,
    pub tasks: usize,
    /// Attempt 1 compiled (runtime error, wrong output or pass).
    pub first_try_compile: usize,
    pub first_try_pass: usize,
    pub final_pass: usize,
    /// Tasks whose last attempt was a model error.
    pub model_errors: usize,
    /// Mean of `attempts - 1` over passing tasks; `None` with none.
    pub mean_fixes_passing: Option<f64>,
    /// Mean of `attempts - 1` over all tasks.
    pub mean_fixes_all: Option<f64>,
    /// Input tokens including cache creation and reads; `None` when never reported.
    pub tokens_in: Option<u64>,
    /// The `cache_read_input_tokens` and `cache_creation_input_tokens` parts of `tokens_in`.
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub tokens_out: Option<u64>,
    pub cost_usd: Option<f64>,
    pub model_wall: Duration,
    pub compile_wall: Duration,
}

impl Metrics {
    #[must_use]
    pub fn rate(&self, count: usize) -> Option<f64> {
        (self.tasks > 0).then(|| count as f64 / self.tasks as f64)
    }

    fn per_task(&self, sum: Option<u64>) -> Option<f64> {
        sum.filter(|_| self.tasks > 0)
            .map(|s| s as f64 / self.tasks as f64)
    }
}

fn add(acc: &mut Option<u64>, v: Option<u64>) {
    if let Some(v) = v {
        *acc = Some(acc.unwrap_or(0) + v);
    }
}

fn mean(xs: &[usize]) -> Option<f64> {
    (!xs.is_empty()).then(|| xs.iter().sum::<usize>() as f64 / xs.len() as f64)
}

#[must_use]
pub fn metrics(results: &[TaskResult], lang: Lang) -> Metrics {
    let rs: Vec<&TaskResult> = results.iter().filter(|r| r.lang == lang).collect();
    let first = |pred: fn(Kind) -> bool| {
        rs.iter()
            .filter(|r| r.attempts.first().is_some_and(|a| pred(a.kind)))
            .count()
    };
    let fixes = |r: &&TaskResult| r.attempts.len().saturating_sub(1);
    let passing: Vec<usize> = rs.iter().filter(|r| r.passed()).map(fixes).collect();
    let all: Vec<usize> = rs.iter().map(fixes).collect();
    let mut m = Metrics {
        lang,
        tasks: rs.len(),
        first_try_compile: first(Kind::compiled),
        first_try_pass: first(|k| k == Kind::Pass),
        final_pass: passing.len(),
        model_errors: rs
            .iter()
            .filter(|r| {
                r.attempts
                    .last()
                    .is_some_and(|a| a.kind == Kind::ModelError)
            })
            .count(),
        mean_fixes_passing: mean(&passing),
        mean_fixes_all: mean(&all),
        tokens_in: None,
        cache_read: None,
        cache_write: None,
        tokens_out: None,
        cost_usd: None,
        model_wall: Duration::ZERO,
        compile_wall: Duration::ZERO,
    };
    for a in rs.iter().flat_map(|r| &r.attempts) {
        let u = &a.usage;
        for t in [
            u.input_tokens,
            u.cache_creation_input_tokens,
            u.cache_read_input_tokens,
        ] {
            add(&mut m.tokens_in, t);
        }
        add(&mut m.cache_read, u.cache_read_input_tokens);
        add(&mut m.cache_write, u.cache_creation_input_tokens);
        add(&mut m.tokens_out, u.output_tokens);
        if let Some(c) = u.cost_usd {
            m.cost_usd = Some(m.cost_usd.unwrap_or(0.0) + c);
        }
        m.model_wall += a.model_wall;
        m.compile_wall += a.compile_wall.unwrap_or_default();
    }
    m
}

/// One finished run.
#[derive(Debug, Clone)]
pub struct Report {
    pub run_id: String,
    pub model_cmd: String,
    pub max_fixes: u32,
    pub context: ContextKind,
    pub langs: Vec<Lang>,
    /// How many times each (task, language) ran.
    pub seeds: usize,
    pub results: Vec<TaskResult>,
    /// Why each (task, language) that ended the run did; not in `results`.
    pub aborted: Vec<String>,
}

/// Mean and min-max of a value over the seeds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread {
    pub mean: f64,
    pub min: f64,
    pub max: f64,
}

impl Spread {
    fn of(values: &[f64]) -> Option<Spread> {
        let first = values.first()?;
        let mut spread = Spread {
            mean: 0.0,
            min: *first,
            max: *first,
        };
        for value in values {
            spread.mean += value;
            spread.min = spread.min.min(*value);
            spread.max = spread.max.max(*value);
        }
        spread.mean /= values.len() as f64;
        Some(spread)
    }

    fn render(self) -> String {
        format!("{:.2} ({:.2}–{:.2})", self.mean, self.min, self.max)
    }

    /// A difference smaller than the two spreads put together is noise.
    fn within_noise(self, other: Spread) -> bool {
        (self.mean - other.mean).abs() <= self.max.max(other.max) - self.min.min(other.min)
    }
}

impl Report {
    /// Per-seed metrics, one `Vec` in `langs` order for each seed.
    fn per_seed(&self) -> Vec<Vec<Metrics>> {
        (0..self.seeds.max(1))
            .map(|seed| {
                let rs: Vec<TaskResult> = self
                    .results
                    .iter()
                    .filter(|r| r.seed == seed)
                    .cloned()
                    .collect();
                self.langs.iter().map(|&l| metrics(&rs, l)).collect()
            })
            .collect()
    }

    /// The one-line headline: first-try pass, then the token ratio to Rust.
    fn headline(&self, ms: &[Metrics]) -> String {
        let find = |lang: Lang| ms.iter().find(|m| m.lang == lang);
        let pct = |m: &Metrics| {
            m.rate(m.first_try_pass)
                .map_or_else(|| "—".to_string(), |r| format!("{:.0}%", r * 100.0))
        };
        let (shiba, rust) = (find(Lang::Shiba), find(Lang::Rust));
        let mut line = String::from("**Headline:**");
        if let Some(s) = shiba {
            line += &format!(" first-try pass shiba {}", pct(s));
        }
        if let Some(r) = rust {
            line += &format!(" / rust {}", pct(r));
        }
        if let (Some(s), Some(r)) = (shiba, rust) {
            match (s.per_task(s.tokens_out), r.per_task(r.tokens_out)) {
                (Some(a), Some(b)) if b > 0.0 => {
                    line += &format!("; output tokens per task shiba/rust = {:.2}", a / b);
                    if let Some(label) = self.noise_label() {
                        line += &format!(" ({label})");
                    }
                }
                _ => line += "; output tokens per task shiba/rust = —",
            }
        }
        line += ".\n\n";
        line
    }

    /// "within noise" when the per-seed shiba/rust token ratios straddle 1.
    fn noise_label(&self) -> Option<&'static str> {
        if self.seeds < 2 {
            return None;
        }
        let ratios: Vec<f64> = self
            .per_seed()
            .iter()
            .filter_map(|seed| {
                let shiba = seed.iter().find(|m| m.lang == Lang::Shiba)?;
                let rust = seed.iter().find(|m| m.lang == Lang::Rust)?;
                let (a, b) = (
                    shiba.per_task(shiba.tokens_out)?,
                    rust.per_task(rust.tokens_out)?,
                );
                (b > 0.0).then_some(a / b)
            })
            .collect();
        let spread = Spread::of(&ratios)?;
        (spread.min <= 1.0 && spread.max >= 1.0).then_some("within noise")
    }

    /// The per-seed table, when there is more than one seed.
    fn seeds_section(&self) -> String {
        if self.seeds < 2 {
            return String::new();
        }
        let per = self.per_seed();
        let langs = &self.langs;
        let mut s = String::from(
            "## Seeds\n\nEach (task, language) ran once per seed: mean and min–max across the seeds.\n\n| metric |",
        );
        for l in langs {
            let _ = write!(s, " {l} |");
        }
        if langs.len() == 2 {
            s += " shiba − rust |";
        }
        s += "\n|---|";
        s += &"---:|".repeat(langs.len());
        if langs.len() == 2 {
            s += "---|";
        }
        s.push('\n');
        /// One row of the per-seed table.
        type Row = (&'static str, fn(&Metrics) -> Option<f64>);
        let rows: [Row; 3] = [
            ("first-try pass rate", |m| m.rate(m.first_try_pass)),
            ("output tokens per task", |m| m.per_task(m.tokens_out)),
            ("cost per task (USD)", |m| {
                m.cost_usd.map(|c| c / m.tasks.max(1) as f64)
            }),
        ];
        for (name, get) in rows {
            let _ = write!(s, "| {name} |");
            let mut spreads = Vec::new();
            for index in 0..langs.len() {
                let values: Vec<f64> = per.iter().filter_map(|seed| get(&seed[index])).collect();
                let spread = Spread::of(&values);
                spreads.push(spread);
                let _ = write!(
                    s,
                    " {} |",
                    spread.map_or_else(|| "—".into(), Spread::render)
                );
            }
            if langs.len() == 2 {
                match (spreads[0], spreads[1]) {
                    (Some(a), Some(b)) => {
                        let label = if a.within_noise(b) {
                            " (within noise)"
                        } else {
                            ""
                        };
                        let _ = write!(s, " {:.2}{label} |", a.mean - b.mean);
                    }
                    _ => s += " — |",
                }
            }
            s.push('\n');
        }
        s.push('\n');
        s
    }
}

impl Report {
    #[must_use]
    pub fn metrics(&self) -> Vec<Metrics> {
        self.langs
            .iter()
            .map(|&l| metrics(&self.results, l))
            .collect()
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        let metrics: serde_json::Map<String, Value> = self
            .metrics()
            .iter()
            .map(|m| (m.lang.name().to_string(), metrics_json(m)))
            .collect();
        let results: Vec<Value> = self
            .results
            .iter()
            .map(|r| {
                json!({
                    "task": r.task,
                    "lang": r.lang.name(),
                    "seed": r.seed,
                    "passed": r.passed(),
                    "attempts": r.attempts.iter().map(|a| json!({
                        "n": a.n,
                        "kind": a.kind.name(),
                        "model_ms": a.model_wall.as_millis() as u64,
                        "compile_ms": a.compile_wall.map(|d| d.as_millis() as u64),
                        "run_ms": a.run_wall.map(|d| d.as_millis() as u64),
                        "input_tokens": a.usage.input_tokens,
                        "output_tokens": a.usage.output_tokens,
                        "cache_creation_input_tokens": a.usage.cache_creation_input_tokens,
                        "cache_read_input_tokens": a.usage.cache_read_input_tokens,
                        "cost_usd": a.usage.cost_usd,
                        "reported_duration_ms": a.usage.duration_ms,
                    })).collect::<Vec<_>>(),
                })
            })
            .collect();
        json!({
            "run_id": self.run_id,
            "model_cmd": self.model_cmd,
            "max_fixes": self.max_fixes,
            "context": self.context.name(),
            "seeds": self.seeds,
            "langs": self.langs.iter().map(|l| l.name()).collect::<Vec<_>>(),
            "metrics": metrics,
            "results": results,
            "aborted": self.aborted,
        })
    }

    #[must_use]
    pub fn to_markdown(&self) -> String {
        let ms = self.metrics();
        let mut s = format!(
            "# shiba-eval run {}\n\nModel command: `{}`; max fixes: {}; context: {}; seeds: {}.\n\n",
            self.run_id, self.model_cmd, self.max_fixes, self.context, self.seeds
        );
        if !self.aborted.is_empty() {
            s += "**Aborted** (not counted below):\n\n";
            for why in &self.aborted {
                let _ = writeln!(s, "- {why}");
            }
            s.push('\n');
        }
        s += &self.headline(&ms);
        s += &self.seeds_section();
        let row = |s: &mut String, name: &str, cell: &dyn Fn(&Metrics) -> String| {
            let _ = write!(s, "| {name} |");
            for m in &ms {
                let _ = write!(s, " {} |", cell(m));
            }
            s.push('\n');
        };
        s += "| metric |";
        for m in &ms {
            let _ = write!(s, " {} |", m.lang);
        }
        s += "\n|---|";
        s += &"---:|".repeat(ms.len());
        s.push('\n');
        let frac = |m: &Metrics, n: usize| match m.rate(n) {
            Some(r) => format!("{n}/{} ({:.1}%)", m.tasks, r * 100.0),
            None => "—".into(),
        };
        let opt = |v: Option<f64>| v.map_or_else(|| "—".into(), |v| format!("{v:.2}"));
        let tokens = |m: &Metrics, t: Option<u64>| match (t, m.per_task(t)) {
            (Some(t), Some(mean)) => format!("{t} / {mean:.0}"),
            _ => "—".into(),
        };
        row(&mut s, "tasks", &|m| m.tasks.to_string());
        row(&mut s, "first-try compile", &|m| {
            frac(m, m.first_try_compile)
        });
        row(&mut s, "first-try pass", &|m| frac(m, m.first_try_pass));
        row(&mut s, "final pass", &|m| frac(m, m.final_pass));
        row(&mut s, "mean fixes (passing)", &|m| {
            opt(m.mean_fixes_passing)
        });
        row(&mut s, "mean fixes (all)", &|m| opt(m.mean_fixes_all));
        row(&mut s, "model errors", &|m| m.model_errors.to_string());
        row(&mut s, "tokens in (sum / per task)", &|m| {
            tokens(m, m.tokens_in)
        });
        row(&mut s, "of which cache read / write (sum)", &|m| {
            let t = |t: Option<u64>| t.map_or_else(|| "—".into(), |t| t.to_string());
            format!("{} / {}", t(m.cache_read), t(m.cache_write))
        });
        row(&mut s, "tokens out (sum / per task)", &|m| {
            tokens(m, m.tokens_out)
        });
        row(&mut s, "cost", &|m| {
            m.cost_usd
                .map_or_else(|| "—".into(), |c| format!("${c:.4}"))
        });
        row(&mut s, "model time", &|m| secs(m.model_wall));
        row(&mut s, "compile time", &|m| secs(m.compile_wall));

        s += "\n## Per task\n\nOne letter per attempt: C compile error, R runtime error, W wrong output, P pass, M model error.\n\n| task |";
        for l in &self.langs {
            let _ = write!(s, " {l} |");
        }
        s += "\n|---|";
        s += &"---|".repeat(self.langs.len());
        s.push('\n');
        let mut tasks: Vec<&str> = Vec::new();
        for r in &self.results {
            if !tasks.contains(&r.task.as_str()) {
                tasks.push(&r.task);
            }
        }
        for t in tasks {
            let _ = write!(s, "| {t} |");
            for &l in &self.langs {
                let cell: String = self
                    .results
                    .iter()
                    .find(|r| r.task == t && r.lang == l)
                    .map_or_else(
                        || "—".into(),
                        |r| r.attempts.iter().map(|a| a.kind.letter()).collect(),
                    );
                let _ = write!(s, " {cell} |");
            }
            s.push('\n');
        }
        s
    }
}

fn secs(d: Duration) -> String {
    format!("{:.1} s", d.as_secs_f64())
}

fn metrics_json(m: &Metrics) -> Value {
    json!({
        "tasks": m.tasks,
        "first_try_compile": m.first_try_compile,
        "first_try_compile_rate": m.rate(m.first_try_compile),
        "first_try_pass": m.first_try_pass,
        "first_try_pass_rate": m.rate(m.first_try_pass),
        "final_pass": m.final_pass,
        "final_pass_rate": m.rate(m.final_pass),
        "model_errors": m.model_errors,
        "mean_fixes_passing": m.mean_fixes_passing,
        "mean_fixes_all": m.mean_fixes_all,
        "tokens_in": m.tokens_in,
        "cache_read_tokens": m.cache_read,
        "cache_write_tokens": m.cache_write,
        "tokens_out": m.tokens_out,
        "tokens_in_per_task": m.per_task(m.tokens_in),
        "tokens_out_per_task": m.per_task(m.tokens_out),
        "cost_usd": m.cost_usd,
        "model_secs": m.model_wall.as_secs_f64(),
        "compile_secs": m.compile_wall.as_secs_f64(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::run::Attempt;
    use crate::Usage;

    fn attempt(n: u32, kind: Kind, tokens: Option<(u64, u64)>) -> Attempt {
        Attempt {
            n,
            kind,
            usage: Usage {
                input_tokens: tokens.map(|t| t.0),
                output_tokens: tokens.map(|t| t.1),
                cache_read_input_tokens: tokens.map(|_| 1000),
                cost_usd: tokens.map(|_| 0.01),
                ..Usage::default()
            },
            model_wall: Duration::from_millis(1500),
            compile_wall: (kind != Kind::ModelError).then_some(Duration::from_millis(250)),
            run_wall: kind.compiled().then_some(Duration::from_millis(5)),
        }
    }

    fn result(task: &str, lang: Lang, kinds: &[Kind], tokens: bool) -> TaskResult {
        TaskResult {
            task: task.into(),
            lang,
            seed: 0,
            attempts: kinds
                .iter()
                .enumerate()
                .map(|(i, &k)| attempt(i as u32 + 1, k, tokens.then_some((10, 100))))
                .collect(),
        }
    }

    fn sample() -> Report {
        use Kind::*;
        Report {
            run_id: "test".into(),
            model_cmd: "sh fake-model.sh".into(),
            max_fixes: 3,
            context: ContextKind::Lean,
            langs: vec![Lang::Shiba, Lang::Rust],
            seeds: 1,
            aborted: Vec::new(),
            results: vec![
                result("01-a", Lang::Shiba, &[Pass], true),
                result("01-a", Lang::Rust, &[Pass], true),
                result("02-b", Lang::Shiba, &[CompileError, Pass], true),
                result(
                    "02-b",
                    Lang::Rust,
                    &[CompileError, CompileError, Pass],
                    true,
                ),
                result("03-c", Lang::Shiba, &[WrongOutput, WrongOutput, Pass], true),
                result("03-c", Lang::Rust, &[RuntimeError, Pass], true),
                result(
                    "04-d",
                    Lang::Shiba,
                    &[CompileError, RuntimeError, WrongOutput, CompileError],
                    true,
                ),
                result("04-d", Lang::Rust, &[ModelError], false),
            ],
        }
    }

    #[test]
    fn metric_arithmetic() {
        let r = sample();
        let s = metrics(&r.results, Lang::Shiba);
        assert_eq!(s.tasks, 4);
        assert_eq!(s.first_try_compile, 2);
        assert_eq!(s.rate(s.first_try_compile), Some(0.5));
        assert_eq!(s.first_try_pass, 1);
        assert_eq!(s.final_pass, 3);
        assert_eq!(s.rate(s.final_pass), Some(0.75));
        // passing: 0, 1, 2; all: 0, 1, 2, 3
        assert_eq!(s.mean_fixes_passing, Some(1.0));
        assert_eq!(s.mean_fixes_all, Some(1.5));
        assert_eq!(s.model_errors, 0);
        // 10 attempts × (10 + 1000 cache) in, × 100 out
        assert_eq!(s.tokens_in, Some(10_100));
        assert_eq!((s.cache_read, s.cache_write), (Some(10_000), None));
        assert_eq!(s.tokens_out, Some(1000));
        assert_eq!(s.per_task(s.tokens_out), Some(250.0));
        assert!((s.cost_usd.unwrap() - 0.10).abs() < 1e-9);
        assert_eq!(s.model_wall, Duration::from_secs(15));
        assert_eq!(s.compile_wall, Duration::from_millis(2500));

        let r = metrics(&r.results, Lang::Rust);
        assert_eq!(r.first_try_compile, 2);
        assert_eq!(r.first_try_pass, 1);
        assert_eq!(r.final_pass, 3);
        assert_eq!(r.model_errors, 1);
        assert_eq!(r.mean_fixes_passing, Some(1.0));
        assert_eq!(r.mean_fixes_all, Some(0.75));
        // The model error reported no usage.
        assert_eq!(r.tokens_out, Some(600));
        assert_eq!(r.compile_wall, Duration::from_millis(1500));
    }

    #[test]
    fn empty_and_unknown() {
        let m = metrics(&[], Lang::Rust);
        assert_eq!(m.tasks, 0);
        assert_eq!(m.rate(0), None);
        assert_eq!(m.mean_fixes_all, None);
        let r = [result("01-a", Lang::Rust, &[Kind::WrongOutput], false)];
        let m = metrics(&r, Lang::Rust);
        assert_eq!(m.mean_fixes_passing, None);
        assert_eq!(m.mean_fixes_all, Some(0.0));
        assert_eq!((m.tokens_in, m.tokens_out, m.cost_usd), (None, None, None));
    }

    #[test]
    fn json_report() {
        let j = sample().to_json();
        let s = &j["metrics"]["shiba"];
        assert_eq!(s["first_try_compile_rate"], 0.5);
        assert_eq!(s["final_pass"], 3);
        assert_eq!(s["mean_fixes_all"], 1.5);
        assert_eq!(j["metrics"]["rust"]["model_errors"], 1);
        assert_eq!(j["results"][1]["attempts"][0]["kind"], "pass");
        assert_eq!(j["results"][7]["attempts"][0]["kind"], "model_error");
        assert_eq!(j["results"][7]["attempts"][0]["compile_ms"], Value::Null);
    }

    #[test]
    fn seeds_section_reports_mean_and_spread() {
        use Kind::*;
        let mut results = Vec::new();
        for seed in 0..2 {
            // shiba passes one task in seed 0 and both in seed 1.
            results.push(TaskResult {
                task: "01-a".into(),
                lang: Lang::Shiba,
                seed,
                attempts: vec![attempt(1, Pass, Some((10, 100)))],
            });
            let kind = if seed == 0 { WrongOutput } else { Pass };
            results.push(TaskResult {
                task: "02-b".into(),
                lang: Lang::Shiba,
                seed,
                attempts: vec![attempt(1, kind, Some((10, 100)))],
            });
            for task in ["01-a", "02-b"] {
                results.push(TaskResult {
                    task: task.into(),
                    lang: Lang::Rust,
                    seed,
                    attempts: vec![attempt(1, Pass, Some((10, 50)))],
                });
            }
        }
        let report = Report {
            run_id: "seeded".into(),
            model_cmd: "m".into(),
            max_fixes: 3,
            context: ContextKind::Lean,
            langs: vec![Lang::Shiba, Lang::Rust],
            seeds: 2,
            results,
            aborted: Vec::new(),
        };
        let md = report.to_markdown();
        assert!(md.contains("## Seeds"), "{md}");
        // shiba first-try pass: 0.5 then 1.0.
        assert!(md.contains("0.75 (0.50–1.00)"), "{md}");
        // shiba 100 tokens per task against rust's 50.
        let headline = |md: &str| {
            md.lines()
                .find(|line| line.starts_with("**Headline:**"))
                .unwrap_or_default()
                .to_string()
        };
        let line = headline(&md);
        assert!(line.contains("shiba/rust = 2.00"), "{line}");
        assert!(!line.contains("within noise"), "{line}");
        // Equal output tokens put the ratio on 1.0: within noise.
        let mut equal = report.clone();
        for r in &mut equal.results {
            if r.lang == Lang::Rust {
                for a in &mut r.attempts {
                    a.usage.output_tokens = Some(100);
                }
            }
        }
        let md = equal.to_markdown();
        let line = headline(&md);
        assert!(line.contains("shiba/rust = 1.00 (within noise)"), "{line}");
    }

    #[test]
    fn markdown_report() {
        insta::assert_snapshot!(sample().to_markdown());
    }
}
