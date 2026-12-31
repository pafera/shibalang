//! `shibac bench --save NAME` and `--compare NAME`: what a benchmark run measured, kept in
//! `target/bench/PACKAGE/NAME.json`, and how a later run differs from it.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

use serde_json::{Map, Value};

use crate::context::Context;

/// What `shibac bench` does with its numbers.
#[derive(Debug, Clone, Default)]
pub struct Options {
    pub save: Option<String>,
    pub compare: Option<String>,
    /// How many percent more than the baseline is an error.
    pub limit: f64,
    /// Compare with a baseline of another compiler.
    pub across_compilers: bool,
}

/// What one iteration of a benchmark costs.
#[derive(Debug, Clone, PartialEq)]
pub struct Cost {
    pub ns: f64,
    pub deviation: f64,
    pub instructions: Option<f64>,
    pub allocations: Option<f64>,
    /// Other programs ran, and the system does not count their instructions here.
    pub ran_programs: bool,
    /// The system did not count the instructions all the time.
    pub lost_count: bool,
    /// It measured something else inside `iter`, which takes as long whatever that is.
    pub nested: bool,
    /// Over how many iterations each call of `iter` counted instructions, and allocations. A
    /// list that grows allocates less often for each the more there are, so a later run makes
    /// as many.
    pub batches: Vec<u64>,
    pub counted: Vec<u64>,
}

impl Cost {
    pub fn fields(&self) -> Map<String, Value> {
        let mut object = Map::new();
        object.insert("ns_per_iter".into(), Value::from(self.ns));
        object.insert("deviation".into(), Value::from(self.deviation));
        for (name, count) in [
            ("instructions_per_iter", self.instructions),
            ("allocations_per_iter", self.allocations),
        ] {
            if let Some(count) = count {
                object.insert(name.into(), Value::from(count));
            }
        }
        for (name, is_so) in [
            ("ran_programs", self.ran_programs),
            ("lost_count", self.lost_count),
            ("nested", self.nested),
        ] {
            if is_so {
                object.insert(name.into(), Value::from(true));
            }
        }
        object
    }

    /// `fields`, and what only a later run needs.
    fn kept(&self) -> Map<String, Value> {
        let mut object = self.fields();
        object.insert("batches".into(), Value::from(self.batches.clone()));
        object.insert("counted".into(), Value::from(self.counted.clone()));
        object
    }

    fn read(value: &Value) -> Option<Cost> {
        let count = |key: &str| match &value[key] {
            Value::Null => Some(None),
            found => (found.as_f64())
                .filter(|count| (0.0..1e18).contains(count))
                .map(Some),
        };
        let is_so = |key: &str| match &value[key] {
            Value::Null => Some(false),
            found => found.as_bool(),
        };
        let rounds = |key: &str| -> Option<Vec<u64>> {
            (value[key].as_array()?.iter()).map(Value::as_u64).collect()
        };
        Some(Cost {
            ns: count("ns_per_iter")??,
            deviation: count("deviation")??,
            instructions: count("instructions_per_iter")?,
            allocations: count("allocations_per_iter")?,
            ran_programs: is_so("ran_programs")?,
            lost_count: is_so("lost_count")?,
            nested: is_so("nested")?,
            batches: rounds("batches")?,
            counted: rounds("counted")?,
        })
    }

    /// Whether `other` counted over as many iterations.
    pub fn has_rounds_of(&self, other: &Cost) -> bool {
        self.batches == other.batches && self.counted == other.counted
    }

    /// The lower of each number of two runs of one build. What it costs is in both; what else
    /// ran, or how threads took turns, is not.
    pub fn lowest(self, other: Cost) -> Cost {
        // Linux may lose the count of instructions in one of them.
        let lower = |a: Option<f64>, b: Option<f64>| match (a, b) {
            (Some(a), Some(b)) => Some(a.min(b)),
            _ => a.or(b),
        };
        let first = if self.ns <= other.ns { &self } else { &other };
        let ran_programs = self.ran_programs || other.ran_programs;
        let instructions = lower(self.instructions, other.instructions).filter(|_| !ran_programs);
        Cost {
            ns: first.ns,
            deviation: first.deviation,
            instructions,
            allocations: lower(self.allocations, other.allocations),
            ran_programs,
            lost_count: instructions.is_none() && (self.lost_count || other.lost_count),
            nested: self.nested || other.nested,
            batches: self.batches,
            counted: self.counted,
        }
    }
}

/// One number of a benchmark in two runs.
struct Pair {
    what: &'static str,
    old: Option<f64>,
    new: Option<f64>,
    /// How much more is no news.
    slack: f64,
    /// Whether it can be above the limit.
    decides: bool,
    /// Over how many iterations it was counted.
    rounds: Option<(Vec<u64>, Vec<u64>)>,
}

impl Pair {
    fn is_above(&self, limit: f64) -> bool {
        let (Some(old), Some(new)) = (self.old, self.new) else {
            return false;
        };
        self.decides && new > old * (1.0 + limit / 100.0) && new - old > self.slack
    }
}

fn pairs(target: &str, old: &Cost, new: &Cost) -> [Pair; 3] {
    [
        Pair {
            what: "time",
            old: Some(old.ns),
            new: Some(new.ns),
            slack: 0.0,
            decides: !has_counter(target),
            rounds: None,
        },
        Pair {
            what: "instructions",
            old: old.instructions,
            new: new.instructions,
            // One more in a loop of three.
            slack: 1.0,
            decides: true,
            rounds: Some((old.batches.clone(), new.batches.clone())),
        },
        Pair {
            what: "allocations",
            old: old.allocations,
            new: new.allocations,
            slack: 0.01,
            decides: true,
            rounds: Some((old.counted.clone(), new.counted.clone())),
        },
    ]
}

/// Time depends on what else runs, so it decides only where nothing can be counted.
fn has_counter(target: &str) -> bool {
    !target.contains("windows") && !target.contains("wasm")
}

/// What the numbers of two runs must share to be compared.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Machine {
    compiler: String,
    target: String,
    cpu: String,
    /// What the command and `[profile.release]` say about the code.
    settings: String,
}

/// What maps hash with in a run that is saved or compared, unless `SHIBA_HASH_SEED` is set. A
/// seed of its own for each process makes the same work cost up to a tenth more or less.
const SEED: &str = "1";

/// The seed the user set for the benchmarks.
fn user_seed(ctx: &Context) -> Result<Option<String>, String> {
    const NAME: &str = "SHIBA_HASH_SEED";
    let seed = match &ctx.child {
        Some(child) => (child.vars.iter().rev())
            .find(|(name, _)| name == NAME)
            .map(|(_, seed)| seed.clone()),
        None => match std::env::var(NAME) {
            Err(std::env::VarError::NotUnicode(_)) => return Err(format!("{NAME} is not text")),
            seed => seed.ok(),
        },
    }
    .filter(|seed| !seed.is_empty());
    match &seed {
        Some(seed) if seed.contains(char::is_control) => {
            Err(format!("{NAME} holds a control character"))
        }
        _ => Ok(seed),
    }
}

/// The seed for a run that is compared with `old` and saved `into` another: theirs, else the
/// user's.
pub fn seed(
    ctx: &Context,
    old: Option<&Baseline>,
    into: Option<&Baseline>,
) -> Result<String, String> {
    let mut seed = user_seed(ctx)?.map(|seed| (seed, String::from("SHIBA_HASH_SEED")));
    for baseline in [old, into].into_iter().flatten() {
        let of = format!("that of the baseline `{}`", baseline.name);
        match &seed {
            Some((seed, whose)) if *seed != baseline.seed => {
                return Err(format!(
                    "the baseline `{}` was measured with the hash seed {}, but {whose} is {seed}",
                    baseline.name, baseline.seed
                ));
            }
            _ => seed = Some((baseline.seed.clone(), of)),
        }
    }
    Ok(seed.map_or_else(|| SEED.to_string(), |(seed, _)| seed))
}

impl Machine {
    fn of(ctx: &Context) -> Machine {
        Machine {
            compiler: crate::commands::version_text().to_string(),
            target: ctx.target.to_string(),
            cpu: cpu(),
            settings: settings(ctx),
        }
    }
}

/// `shibac bench` always builds with this profile, and LLVM unless it says otherwise.
fn settings(ctx: &Context) -> String {
    let spec = ctx.root_package().manifest.profile_spec("release");
    let spec = spec.as_ref();
    let text = |value: Option<&String>, otherwise: &str| {
        value.map_or_else(|| otherwise.to_string(), Clone::clone)
    };
    let opt = spec.and_then(|spec| spec.opt).unwrap_or(3);
    let mut features = String::new();
    for package in &ctx.packages {
        let mut names = package.features.clone();
        names.sort();
        if !names.is_empty() {
            let _ = write!(
                features,
                ", features of {}: {}",
                package.manifest.package.name,
                names.join(" ")
            );
        }
    }
    if ctx.globals.sanitize {
        features.push_str(", sanitized");
    }
    format!(
        "backend {}, opt {opt}, opt of dependencies {}, lto {}, overflow checks {}, \
         target cpu {}, panic {}{features}",
        text(spec.and_then(|spec| spec.backend.as_ref()), "llvm"),
        spec.and_then(|spec| spec.deps_opt).unwrap_or(opt),
        text(spec.and_then(|spec| spec.lto.as_ref()), "default"),
        spec.and_then(|spec| spec.overflow_checks).unwrap_or(true),
        text(spec.and_then(|spec| spec.target_cpu.as_ref()), "default"),
        text(spec.and_then(|spec| spec.panic.as_ref()), "abort"),
    )
}

/// A saved run.
#[derive(Debug)]
pub struct Baseline {
    name: String,
    machine: Machine,
    seed: String,
    benches: BTreeMap<String, Cost>,
}

fn path_of(ctx: &Context, name: &str) -> Result<PathBuf, String> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    if name.is_empty() || name.starts_with(['.', '-']) || !name.chars().all(is_plain) {
        return Err(format!(
            "`{name}` cannot name a baseline: use letters, digits, `-`, `_` and `.`"
        ));
    }
    // With what is added to it, a file's name is 255 bytes at most.
    if name.len() > 200 {
        return Err(String::from("a baseline's name has at most 200 characters"));
    }
    // Packages may share a target folder.
    let package = &ctx.root_package().manifest.package.name;
    let dir = ctx.target_dir.join("bench").join(package);
    Ok(dir.join(format!("{name}.json")))
}

/// The name a run is saved under can be used. Told before anything is built.
pub fn check_name(ctx: &Context, name: &str) -> Result<(), String> {
    path_of(ctx, name).map(|_| ())
}

/// The baseline that a run of some of the benchmarks is saved into; `None` when there is none.
/// Also asked before the build, to refuse early.
pub fn load_to_extend(ctx: &Context, name: &str) -> Result<Option<Baseline>, String> {
    if !path_of(ctx, name)?.exists() {
        return Ok(None);
    }
    load(ctx, name, false)
        .map(Some)
        .map_err(|why| format!("{why}\nonly a run without a filter can be saved as `{name}`"))
}

/// The baseline `name`, if a run of this compiler here can be compared with it.
pub fn load(ctx: &Context, name: &str, across_compilers: bool) -> Result<Baseline, String> {
    let path = path_of(ctx, name)?;
    // Opening a pipe would wait for a writer.
    if std::fs::metadata(&path).is_ok_and(|found| !found.is_file()) {
        return Err(format!("{} is not a file", path.display()));
    }
    let text = std::fs::read_to_string(&path).map_err(|why| {
        format!(
            "no baseline `{name}` ({}: {why}); `shibac bench --save {name}` makes one",
            path.display()
        )
    })?;
    let baseline = parse(name, &text).ok_or_else(|| {
        format!(
            "{} is not a baseline; save it again with `shibac bench --save {name}`",
            path.display()
        )
    })?;
    let here = Machine::of(ctx);
    let mut differs = Vec::new();
    for (what, old, new) in [
        ("target", &baseline.machine.target, &here.target),
        ("CPU", &baseline.machine.cpu, &here.cpu),
        ("build", &baseline.machine.settings, &here.settings),
    ] {
        if old != new {
            differs.push(format!("its {what} is `{old}`, this one's `{new}`"));
        }
    }
    if !differs.is_empty() {
        return Err(format!(
            "the baseline `{name}` cannot be compared: {}",
            differs.join("; ")
        ));
    }
    if baseline.machine.compiler != here.compiler && !across_compilers {
        return Err(format!(
            "the baseline `{name}` is of shibac {}, this is {}; `--across-compilers` compares them",
            baseline.machine.compiler, here.compiler
        ));
    }
    Ok(baseline)
}

fn parse(name: &str, text: &str) -> Option<Baseline> {
    let value: Value = serde_json::from_str(text).ok()?;
    // Shown in the terminal later.
    let is_shown = |text: &str| !text.contains(char::is_control);
    let word = |key: &str| {
        (value[key].as_str())
            .filter(|text| is_shown(text))
            .map(str::to_string)
    };
    let mut benches = BTreeMap::new();
    for (bench, cost) in value["benches"].as_object()? {
        if !is_shown(bench) {
            return None;
        }
        benches.insert(bench.clone(), Cost::read(cost)?);
    }
    Some(Baseline {
        name: name.to_string(),
        machine: Machine {
            compiler: word("shibac")?,
            target: word("target")?,
            cpu: word("cpu")?,
            settings: word("settings")?,
        },
        seed: word("hash_seed")?,
        benches,
    })
}

/// Keep `costs` as the baseline `name`: in place of an older one, or `into` it.
pub fn save(
    ctx: &Context,
    name: &str,
    costs: &[(String, Cost)],
    into: bool,
    seed: &str,
) -> Result<PathBuf, String> {
    let path = path_of(ctx, name)?;
    let failed = |why: std::io::Error| format!("cannot write {}: {why}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(failed)?;
    }
    // Another run may have saved while this one was measured, or do so now.
    let _held = crate::target_lock::hold(&path);
    let old = if into {
        load_to_extend(ctx, name)?
    } else {
        None
    };
    if let Some(old) = old.as_ref().filter(|old| old.seed != seed) {
        return Err(format!(
            "`{name}` was saved with the hash seed {} meanwhile, this run had {seed}",
            old.seed
        ));
    }
    let machine = Machine::of(ctx);
    let mut all = old.map(|old| old.benches).unwrap_or_default();
    all.extend(costs.iter().cloned());
    let benches: Map<String, Value> = (all.into_iter())
        .map(|(bench, cost)| (bench, Value::Object(cost.kept())))
        .collect();
    let value = serde_json::json!({
        "shibac": machine.compiler,
        "target": machine.target,
        "cpu": machine.cpu,
        "settings": machine.settings,
        "hash_seed": seed,
        "benches": benches,
    });
    // Whole or not at all: a stopped run must not leave half of one.
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let written =
        std::fs::write(&temp, format!("{value:#}\n")).and_then(|()| std::fs::rename(&temp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written.map_err(failed)?;
    Ok(path)
}

/// How a run differs from a baseline.
#[derive(Debug, Default)]
pub struct Comparison {
    pub text: String,
    pub data: Vec<Value>,
    /// The benchmarks above the limit.
    pub over: usize,
    /// What could not be compared, one line each.
    pub missing: Vec<String>,
    /// What the numbers do not say.
    pub notes: Vec<String>,
}

impl Baseline {
    pub fn cost(&self, bench: &str) -> Option<&Cost> {
        self.benches.get(bench)
    }

    /// Whether `new` is above the limit for `bench`.
    pub fn is_over(&self, bench: &str, new: &Cost, limit: f64) -> bool {
        self.cost(bench).is_some_and(|old| {
            (pairs(&self.machine.target, old, new).iter()).any(|pair| pair.is_above(limit))
        })
    }

    /// Compare `costs` with the benchmarks that `selects` takes.
    pub fn compare(
        &self,
        ctx: &Context,
        costs: &[(String, Cost)],
        limit: f64,
        selects: impl Fn(&str) -> bool,
    ) -> Comparison {
        let here = crate::commands::version_text();
        self.compare_from(here, &ctx.target.to_string(), costs, limit, selects)
    }

    fn compare_from(
        &self,
        compiler: &str,
        target: &str,
        costs: &[(String, Cost)],
        limit: f64,
        selects: impl Fn(&str) -> bool,
    ) -> Comparison {
        let mut out = Comparison::default();
        let _ = write!(out.text, "\ncompared with `{}`", self.name);
        if self.machine.compiler != compiler {
            let _ = write!(
                out.text,
                " of shibac {} (this is {compiler})",
                self.machine.compiler
            );
        }
        out.text.push('\n');
        let mut is_uncounted = false;
        for (bench, new) in costs {
            let Some(old) = self.benches.get(bench) else {
                out.missing.push(format!("{bench}: not in the baseline"));
                out.data
                    .push(serde_json::json!({ "name": bench, "missing": "old" }));
                continue;
            };
            if new.batches.is_empty() && new.counted.is_empty() {
                (out.missing).push(format!(
                    "{bench}: it never calls `iter`, so nothing is measured"
                ));
                (out.data).push(serde_json::json!({ "name": bench, "missing": "new" }));
                continue;
            }
            if old.nested || new.nested {
                out.missing.push(format!(
                    "{bench}: it measures inside `iter`, which takes as long whatever it measures"
                ));
            }
            is_uncounted |= old.instructions.is_none()
                && new.instructions.is_none()
                && new.allocations.is_some()
                && ![old, new]
                    .iter()
                    .any(|one| one.ran_programs || one.lost_count);
            let mut parts = Vec::new();
            let mut is_over = false;
            let mut fields = Map::new();
            fields.insert("name".into(), Value::String(bench.clone()));
            let ran_programs = old.ran_programs || new.ran_programs;
            let lost_count = old.lost_count || new.lost_count;
            for pair in pairs(target, old, new) {
                let what = pair.what;
                if what == "instructions" && (ran_programs || lost_count) {
                    out.missing.push(if ran_programs {
                        format!(
                            "{bench}: it runs other programs, whose instructions this system \
                             does not count"
                        )
                    } else {
                        format!(
                            "{bench}: the system stopped to count the instructions in {}",
                            if new.lost_count {
                                "this run"
                            } else {
                                "the baseline"
                            }
                        )
                    });
                    continue;
                }
                let (old, new) = match (pair.old, pair.new) {
                    (Some(old), Some(new)) => (old, new),
                    (None, None) => continue,
                    (old, _) => {
                        let run = if old.is_none() {
                            "the baseline"
                        } else {
                            "this run"
                        };
                        out.missing
                            .push(format!("{bench}: {run} has no count of {what}"));
                        continue;
                    }
                };
                if let Some((then, now)) = pair.rounds.as_ref().filter(|(then, now)| then != now) {
                    out.missing.push(format!(
                        "{bench}: {what} are over {now:?} iterations, in the baseline over \
                         {then:?}: it is much slower now, or calls `iter` differently"
                    ));
                }
                let above = pair.is_above(limit);
                is_over |= above;
                let mark = if above { " (above the limit)" } else { "" };
                parts.push(format!("{what} {}{mark}", change(old, new)));
                fields.insert(
                    what.into(),
                    serde_json::json!({ "old": old, "new": new, "over": above }),
                );
            }
            out.over += usize::from(is_over);
            let _ = writeln!(out.text, "  {bench}: {}", parts.join(", "));
            out.data.push(Value::Object(fields));
        }
        for bench in self.benches.keys().filter(|bench| selects(bench)) {
            if !costs.iter().any(|(name, _)| name == bench) {
                out.missing
                    .push(format!("{bench}: in the baseline, but not in this run"));
                out.data
                    .push(serde_json::json!({ "name": bench, "missing": "new" }));
            }
        }
        if is_uncounted && has_counter(target) {
            let why = if target.contains("linux") {
                " (see /proc/sys/kernel/perf_event_paranoid)"
            } else {
                ""
            };
            out.notes.push(format!(
                "no count of instructions here{why}, so only allocations are held to the limit"
            ));
        }
        if out.over != 0 && !has_counter(target) {
            out.notes.push(String::from(
                "no count of instructions here, so time decides, and it varies by itself",
            ));
        }
        for note in &out.notes {
            let _ = writeln!(out.text, "  {note}");
        }
        if out.over != 0 {
            let _ = writeln!(
                out.text,
                "{} of {} above the limit of {limit} %",
                out.over,
                costs.len()
            );
        }
        if !out.missing.is_empty() {
            let _ = writeln!(
                out.text,
                "not compared (`--save {}` helps only where the baseline lacks something):",
                self.name
            );
            for line in &out.missing {
                let _ = writeln!(out.text, "  {line}");
            }
        }
        out
    }
}

/// `12.5 -> 13.0 (+4.0 %)`.
fn change(old: f64, new: f64) -> String {
    let shown = |value: f64| {
        if value >= 1000.0 || value.fract() == 0.0 {
            format!("{value:.0}")
        } else {
            format!("{value:.2}")
        }
    };
    let percent = if old.total_cmp(&new).is_eq() {
        String::from("same")
    } else if old == 0.0 {
        String::from("was none")
    } else {
        format!("{:+.1} %", (new / old - 1.0) * 100.0)
    };
    format!("{} -> {} ({percent})", shown(old), shown(new))
}

/// The CPU's name, or `unknown`.
fn cpu() -> String {
    let name = if cfg!(target_os = "macos") {
        std::process::Command::new("/usr/sbin/sysctl")
            .args(["-n", "machdep.cpu.brand_string"])
            .output()
            .ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
    } else if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/cpuinfo")
            .ok()
            .map(|text| linux_cpu(&text))
    } else {
        std::env::var("PROCESSOR_IDENTIFIER").ok()
    };
    name.map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| String::from("unknown"))
}

/// An x86 has a `model name`; an ARM core only numbers.
fn linux_cpu(text: &str) -> String {
    let field = |key: &str| {
        text.lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.trim() == key)
            .map(|(_, value)| value.trim().to_string())
    };
    field("model name").unwrap_or_else(|| {
        ["CPU implementer", "CPU part", "CPU variant"]
            .iter()
            .filter_map(|key| field(key))
            .collect::<Vec<_>>()
            .join(" ")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cost(ns: f64, instructions: Option<f64>, allocations: Option<f64>) -> Cost {
        Cost {
            ns,
            deviation: 0.0,
            instructions,
            allocations,
            ran_programs: false,
            lost_count: false,
            nested: false,
            batches: vec![8],
            counted: vec![8],
        }
    }

    fn compared(target: &str, old: Cost, new: Cost, limit: f64) -> Comparison {
        let baseline = Baseline {
            name: "old".into(),
            machine: Machine {
                compiler: "1".into(),
                target: target.into(),
                cpu: "c".into(),
                settings: "s".into(),
            },
            seed: SEED.into(),
            benches: BTreeMap::from([("a".to_string(), old)]),
        };
        baseline.compare_from("1", target, &[("a".to_string(), new)], limit, |_| true)
    }

    #[test]
    fn counts_decide_and_time_does_not() {
        let target = "aarch64-apple-darwin";
        let old = cost(10.0, Some(1000.0), Some(2.0));
        let over = |new, limit| compared(target, old.clone(), new, limit).over;
        assert_eq!(over(cost(99.0, Some(1049.0), Some(2.0)), 5.0), 0);
        assert_eq!(over(cost(10.0, Some(1051.0), Some(2.0)), 5.0), 1);
        assert_eq!(over(cost(10.0, Some(1051.0), Some(2.0)), 6.0), 0);
        assert_eq!(over(cost(10.0, Some(1000.0), Some(3.0)), 5.0), 1);
        assert_eq!(over(cost(10.0, Some(500.0), Some(0.0)), 5.0), 0);
    }

    #[test]
    fn the_first_allocation_is_above_any_limit_and_one_instruction_is_not() {
        let old = cost(1.0, Some(3.0), Some(0.0));
        let new = |instructions, allocations| cost(1.0, Some(instructions), Some(allocations));
        let target = "aarch64-apple-darwin";
        assert_eq!(compared(target, old.clone(), new(4.0, 0.0), 5.0).over, 0);
        assert_eq!(compared(target, old, new(3.0, 1.0), 5.0).over, 1);
    }

    #[test]
    fn without_a_counter_allocations_decide_and_on_windows_time() {
        let old = cost(10.0, None, Some(1.0));
        let slow = cost(20.0, None, Some(1.0));
        let linux = compared("x86_64-unknown-linux-gnu", old.clone(), slow.clone(), 5.0);
        assert_eq!(linux.over, 0);
        assert!(linux.text.contains("perf_event_paranoid"), "{}", linux.text);
        assert!(linux.missing.is_empty(), "{:?}", linux.missing);
        let windows = compared("x86_64-pc-windows-gnu", old, slow, 5.0);
        assert_eq!(windows.over, 1, "{}", windows.text);
    }

    #[test]
    fn what_only_one_run_has_is_named() {
        let target = "x86_64-unknown-linux-gnu";
        let old = cost(10.0, Some(9.0), Some(1.0));
        let new = compared(target, old.clone(), cost(10.0, None, None), 5.0);
        assert_eq!(new.over, 0);
        assert_eq!(new.missing.len(), 2, "{:?}", new.missing);
        let new = compared(target, cost(10.0, None, Some(1.0)), old.clone(), 5.0);
        assert_eq!(
            new.missing,
            ["a: the baseline has no count of instructions"]
        );

        let baseline = Baseline {
            name: "old".into(),
            machine: Machine {
                compiler: "1".into(),
                target: target.into(),
                cpu: "c".into(),
                settings: "s".into(),
            },
            seed: SEED.into(),
            benches: BTreeMap::from([
                ("a".to_string(), old.clone()),
                ("b".to_string(), old.clone()),
            ]),
        };
        let costs = [("c".to_string(), old)];
        let missing = |selects: fn(&str) -> bool| {
            (baseline.compare_from("1", target, &costs, 5.0, selects)).missing
        };
        assert_eq!(missing(|_| true).len(), 3);
        assert_eq!(missing(|name| name != "b").len(), 2);
    }

    #[test]
    fn a_run_over_fewer_iterations_is_named() {
        let old = cost(10.0, Some(9.0), Some(1.0));
        let mut new = old.clone();
        new.batches = vec![4];
        let found = compared("aarch64-apple-darwin", old.clone(), new, 5.0);
        assert_eq!(found.missing.len(), 1, "{:?}", found.missing);
        let lowest = old.clone().lowest(cost(7.0, Some(11.0), None));
        assert_eq!(lowest, cost(7.0, Some(9.0), Some(1.0)));

        // One of the runs has no count, by chance or for good.
        let target = "aarch64-apple-darwin";
        let lost = Cost {
            lost_count: true,
            ..cost(7.0, None, Some(1.0))
        };
        assert!(!old.clone().lowest(lost.clone()).lost_count);
        let programs = Cost {
            ran_programs: true,
            ..cost(7.0, None, Some(1.0))
        };
        let both = old.clone().lowest(programs.clone());
        assert!(both.instructions.is_none() && both.ran_programs);
        for (one, why) in [(lost, "stopped to count"), (programs, "other programs")] {
            for (then, now) in [(&one, &one), (&old, &one), (&one, &old)] {
                let found = compared(target, then.clone(), now.clone(), 5.0);
                assert_eq!(found.missing.len(), 1, "{:?}", found.missing);
                assert!(found.missing[0].contains(why), "{:?}", found.missing);
                assert!(found.notes.is_empty(), "{:?}", found.notes);
            }
        }
    }

    #[test]
    fn a_baseline_reads_what_was_written() {
        let old = cost(1.5, None, Some(2.0));
        let text = serde_json::json!({
            "shibac": "1", "target": "t", "cpu": "c", "settings": "s",
            "hash_seed": "1",
            "benches": { "a": old.kept() },
        })
        .to_string();
        let read = parse("old", &text).expect("a baseline");
        assert_eq!(read.benches["a"], old);
        assert!(parse("old", "{}").is_none());
        for wrong in ["-2.0", "\"2\"", "1e300"] {
            assert!(parse("old", &text.replace("2.0", wrong)).is_none());
        }
    }

    #[test]
    fn linux_names_an_arm_core_by_its_numbers() {
        assert_eq!(linux_cpu("processor : 0\nmodel name\t: Zen 4\n"), "Zen 4");
        let arm = "CPU implementer\t: 0x41\nCPU variant\t: 0x3\nCPU part\t: 0xd0c\n";
        assert_eq!(linux_cpu(arm), "0x41 0xd0c 0x3");
    }
}
