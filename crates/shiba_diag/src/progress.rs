//! A build's progress as one stderr line redrawn in place (`\r` and
//! erase-line, about 10 Hz): bar, percentage, `stage k/N`, the pass and its
//! count, the pass's and the whole run's elapsed time. Off unless
//! [`begin`] or [`begin_remote`] turned it on; then every stderr line the
//! compiler writes goes through [`hold`], which clears the line first.
//!
//! `eta ~Ns` from the last successful run's time and count per pass
//! segment (pass and count unit, per compile), kept in `progress-<kind>.tsv`
//! beside the incremental manifest ([`history`]).
//!
//! A command of several steps ([`begin_steps`]) names them itself: the compiler's
//! passes in it are not shown.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// A build's passes in order (the `SHIBA_TIMINGS` labels), each with a fixed
/// share of the bar: codegen is ~87% of a release build of the
/// port, so it weighs most. `codegen` stands for `codegen-llvm` too.
const STAGES: [(&str, u32); 18] = [
    ("select", 2),
    ("layout", 1),
    ("load", 2),
    ("cfg", 1),
    ("expand", 1),
    ("include", 3),
    ("collect", 1),
    ("resolve", 1),
    ("dense", 1),
    ("global", 1),
    ("keys", 1),
    ("bodies", 10),
    ("mono", 5),
    ("unwind analysis", 1),
    ("codegen", 60),
    ("write", 1),
    ("graph", 1),
    ("link", 2),
];

/// `check`'s passes: [`STAGES`] through `bodies`.
const CHECK_STAGES: usize = 12;

/// The redraw period.
const PERIOD: Duration = Duration::from_millis(100);

/// The bar's width in cells.
const BAR: usize = 20;

/// Erase the line and return to its start.
const CLEAR: &[u8] = b"\r\x1b[2K";

static ON: AtomicBool = AtomicBool::new(false);
/// The display shows a command's own steps.
static STEPS: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static STATE: Mutex<Option<State>> = Mutex::new(None);
/// The last [`start`]'s number: a ticker whose number is older stops.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// A count's items done before its own rate is used.
const FEW: u64 = 3;

/// The history file's first line.
const MAGIC: &str = "shiba-progress 1";

/// What a daemon sends each progress snapshot through.
pub type Sender = Box<dyn FnMut(&[u8]) + Send>;

/// Where the line goes.
enum Sink {
    /// This process's stderr, at most `width` columns.
    Terminal { width: usize },
    /// A daemon's client, as [`snapshot`] lines.
    Remote(Sender),
}

struct State {
    /// Which [`begin`] this is, so an old ticker stops.
    generation: u64,
    /// How many of [`STAGES`] the command runs.
    stages: usize,
    started: Instant,
    stage: String,
    stage_at: Instant,
    /// The passes running, outermost first, each with its start.
    nested: Vec<(String, Instant)>,
    /// The stage's 1-based place in [`STAGES`]; 0 before the first.
    slot: usize,
    unit: String,
    /// The part of the stage the count spans, as fractions.
    span: (f64, f64),
    /// A line is on screen.
    shown: bool,
    /// Between compiles: nothing is drawn until the next stage.
    paused: bool,
    /// The last snapshot sent, for [`Sink::Remote`].
    sent: Vec<u8>,
    sink: Sink,
    /// Compiles finished so far, part of a segment's key.
    compile: usize,
    /// This run's segments, in the order they began.
    segments: Vec<Segment>,
    /// The running segment.
    current: Option<Running>,
    /// Where `recorded` came from and this run goes ([`history`]).
    path: Option<PathBuf>,
    /// The last successful run's segments; `None`: no eta.
    recorded: Option<Vec<Segment>>,
    /// The place in `recorded` after the last segment found there.
    matched: usize,
    /// A compile failed: this run is not recorded.
    failed: bool,
    /// A daemon's eta and when it came ([`apply`]).
    remote_eta: Option<(f64, Instant)>,
    /// A command's own steps ([`begin_steps`]).
    steps: Option<Steps>,
}

/// The steps of a command that is more than one build.
struct Steps {
    /// Each with its share of the bar.
    all: Vec<(&'static str, u32)>,
    /// What is worked on now.
    now: Vec<String>,
    /// The sizes of the running step's items that are done, and of all.
    size: (u64, u64),
    /// The most of the bar shown so far: a step that runs again does not shorten it.
    most: f64,
}

/// The running segment: its place in `segments`, its start, its place in
/// `recorded`, and when its count was first seen above 0, with that count.
#[derive(Clone, Copy)]
struct Running {
    at: usize,
    from: Instant,
    found: Option<usize>,
    first: Option<(Instant, u64)>,
}

/// One pass (and count unit) of one compile: its wall time and count.
#[derive(Debug, Clone, PartialEq)]
struct Segment {
    key: String,
    secs: f64,
    count: u64,
}

fn lock() -> MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Turn the display on for a command; `check` runs only the front passes.
/// `width` is the terminal's (0: unknown).
pub fn begin(check: bool, width: usize) {
    start(check, None, Sink::Terminal { width });
}

/// Turn the display on for a command of the steps `all`, each with its share of the bar.
pub fn begin_steps(all: Vec<(&'static str, u32)>, width: usize) {
    let steps = Steps {
        all,
        now: Vec::new(),
        size: (0, 0),
        most: 0.0,
    };
    start(false, Some(steps), Sink::Terminal { width });
}

/// The step `label` starts. It has `count` items called `unit`, if it is counted, which are
/// `size` together. A label that [`begin_steps`] did not get is another round of the last step.
pub fn step(label: &str, unit: &str, count: usize, size: usize) {
    if !on() {
        return;
    }
    if let Some(state) = lock().as_mut() {
        let Some(steps) = &mut state.steps else {
            return;
        };
        steps.now.clear();
        steps.size = (0, size as u64);
        if let Some(at) = steps.all.iter().position(|(name, _)| *name == label) {
            state.slot = state.slot.max(at + 1);
        }
        state.stage = label.to_string();
        state.stage_at = Instant::now();
        state.unit = unit.to_string();
        state.paused = false;
        DONE.store(0, Ordering::Relaxed);
        TOTAL.store(count as u64, Ordering::Relaxed);
        state.draw();
    }
}

/// An item of a step, worked on until this drops.
pub struct Item(Option<(String, usize)>);

/// The running step works on `name`, an item of `size`. Free when no steps are shown.
#[must_use]
pub fn item(name: impl std::fmt::Display, size: usize) -> Item {
    if !STEPS.load(Ordering::Relaxed) {
        return Item(None);
    }
    // The name of a file may hold anything.
    let name = name.to_string().replace(char::is_control, "?");
    if let Some(steps) = lock().as_mut().and_then(|state| state.steps.as_mut()) {
        steps.now.push(name.clone());
    }
    Item(Some((name, size)))
}

impl Drop for Item {
    fn drop(&mut self) {
        let Some((name, size)) = self.0.take() else {
            return;
        };
        if let Some(steps) = lock().as_mut().and_then(|state| state.steps.as_mut()) {
            if let Some(at) = steps.now.iter().position(|one| *one == name) {
                steps.now.remove(at);
                steps.size.0 += size as u64;
                DONE.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
}

/// A daemon serving a client that shows progress: `send` gets each change.
pub fn begin_remote(check: bool, send: Sender) {
    start(check, None, Sink::Remote(send));
}

fn start(check: bool, steps: Option<Steps>, sink: Sink) {
    let mut state = lock();
    STEPS.store(steps.is_some(), Ordering::Relaxed);
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    let now = Instant::now();
    *state = Some(State {
        generation,
        stages: if check { CHECK_STAGES } else { STAGES.len() },
        started: now,
        stage: String::new(),
        stage_at: now,
        nested: Vec::new(),
        slot: 0,
        unit: String::new(),
        span: (0.0, 1.0),
        shown: false,
        paused: true,
        sent: Vec::new(),
        sink,
        compile: 0,
        segments: Vec::new(),
        current: None,
        path: None,
        recorded: None,
        matched: 0,
        failed: false,
        remote_eta: None,
        steps,
    });
    DONE.store(0, Ordering::Relaxed);
    TOTAL.store(0, Ordering::Relaxed);
    ON.store(true, Ordering::Release);
    drop(state);
    let _ = std::thread::Builder::new()
        .name("progress".into())
        .spawn(move || ticker(generation));
}

fn ticker(generation: u64) {
    loop {
        std::thread::sleep(PERIOD);
        if !on() {
            return;
        }
        let mut state = lock();
        match state.as_mut() {
            Some(state) if state.generation == generation => state.draw(),
            _ => return,
        }
    }
}

/// Turn the display off and erase its line.
pub fn end() {
    if !ON.swap(false, Ordering::AcqRel) {
        return;
    }
    let mut state = lock();
    if let Some(state) = state.as_mut() {
        state.clear();
        if let Sink::Remote(send) = &mut state.sink {
            send(b"end");
        }
        state.save();
    }
    *state = None;
}

/// This run's compiles build in `dir` (the first call wins): the last
/// successful run's times are read from there, and this one's written there
/// at [`end`].
pub fn history(dir: &Path) {
    if !passes() {
        return;
    }
    let mut state = lock();
    let Some(state) = state.as_mut() else {
        return;
    };
    if state.path.is_some() {
        return;
    }
    let kind = if state.stages == CHECK_STAGES {
        "check"
    } else {
        "build"
    };
    let path = dir.join(format!("progress-{kind}.tsv"));
    state.recorded = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| parse(&text));
    state.path = Some(path);
}

/// A compile failed, so this run's times are not kept.
pub fn failed() {
    if !passes() {
        return;
    }
    if let Some(state) = lock().as_mut() {
        state.failed = true;
    }
}

/// The history file's segments; `None` when it is not one.
fn parse(text: &str) -> Option<Vec<Segment>> {
    let mut lines = text.lines();
    if lines.next()? != MAGIC {
        return None;
    }
    lines
        .map(|line| {
            let (key, rest) = line.rsplit_once('\t')?;
            let (key, secs) = key.rsplit_once('\t')?;
            let secs: f64 = secs.parse().ok()?;
            (secs.is_finite() && secs >= 0.0).then_some(())?;
            Some(Segment {
                key: key.to_string(),
                secs,
                count: rest.parse().ok()?,
            })
        })
        .collect()
}

/// The history file's text.
fn render(segments: &[Segment]) -> String {
    let mut text = format!("{MAGIC}\n");
    for segment in segments {
        text.push_str(&format!(
            "{}\t{:.3}\t{}\n",
            segment.key, segment.secs, segment.count
        ));
    }
    text
}

/// Seconds left of a segment that has run `elapsed` and done `done` of
/// `total`, and had done `first` `since` seconds ago (its first items seen);
/// `recorded` is its last run's time and count. Without a count, or before
/// a few items: the recorded time (scaled by the count) minus `elapsed`,
/// floored at 0. After: this run's rate, from the start or, when parallel
/// items finish together after a lag, from `first` (the lower); used alone
/// when the run is much faster than the recorded one (a reuse, or a steady
/// rate twice its pace) or past it, else blended with the recorded rest by
/// the share done.
fn rest(
    recorded: Option<(f64, u64)>,
    elapsed: f64,
    done: u64,
    total: u64,
    (since, first): (f64, u64),
) -> f64 {
    let scaled = recorded.map(|(secs, count)| {
        if total > 0 && count > 0 {
            secs * total as f64 / count as f64
        } else {
            secs
        }
    });
    let fallback = scaled.map_or(0.0, |secs| (secs - elapsed).max(0.0));
    if total == 0 || done >= total || done < FEW {
        return fallback;
    }
    let left = (total - done) as f64;
    let mut rate = elapsed / done as f64 * left;
    if done >= first.saturating_add(FEW) {
        rate = rate.min(since / (done - first) as f64 * left);
    }
    let share = done as f64 / total as f64;
    // Twice the recorded pace, by the share done or by a steady rate.
    let steady = done >= first.saturating_add(2 * FEW) && 2.0 * rate < fallback;
    match scaled {
        Some(secs) if elapsed < secs && share < 2.0 * elapsed / secs && !steady => {
            (1.0 - share) * fallback + share * rate
        }
        _ => rate,
    }
}

/// `~Ns` under a minute, `~MmSSs` from one.
fn eta_text(secs: f64) -> String {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let secs = secs.max(0.0).round() as u64;
    if secs < 60 {
        format!("~{secs}s")
    } else {
        format!("~{}m{:02}s", secs / 60, secs % 60)
    }
}

/// Whether the display is on.
#[must_use]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Whether the compiler's passes are shown.
fn passes() -> bool {
    on() && !STEPS.load(Ordering::Relaxed)
}

/// A pass starts (`Timing::start`'s label).
pub fn stage(label: &str) {
    if !passes() {
        return;
    }
    let mut state = lock();
    if let Some(state) = state.as_mut() {
        state.enter(label);
    }
}

/// The pass `label` ended: a pass it ran inside is shown again.
pub fn leave(label: &str) {
    if !passes() {
        return;
    }
    let mut state = lock();
    if let Some(state) = state.as_mut() {
        if state.nested.last().is_some_and(|(top, _)| top == label) {
            state.nested.pop();
            if let Some((outer, at)) = state.nested.last().cloned() {
                state.show(&outer);
                state.stage_at = at;
                state.draw();
            }
        }
    }
}

/// The running pass does `total` items, spanning `from..to` of it.
pub fn count(unit: &str, total: usize, from: f64, to: f64) {
    if !passes() {
        return;
    }
    let mut state = lock();
    if let Some(state) = state.as_mut() {
        let now = Instant::now();
        state.close(now);
        state.unit.clear();
        state.unit.push_str(unit);
        state.span = (from, to);
        DONE.store(0, Ordering::Relaxed);
        TOTAL.store(total as u64, Ordering::Relaxed);
        state.open(now);
    }
}

/// One item of the running count is done.
pub fn tick() {
    if passes() {
        DONE.fetch_add(1, Ordering::Relaxed);
    }
}

/// A compile ended: erase the line until the next pass starts.
pub fn pause() {
    if !passes() {
        return;
    }
    let mut state = lock();
    if let Some(state) = state.as_mut() {
        state.clear();
        if state.current.is_some() {
            state.close(Instant::now());
            state.compile += 1;
        }
        state.paused = true;
        state.slot = 0;
        state.stage.clear();
        state.nested.clear();
        TOTAL.store(0, Ordering::Relaxed);
        state.draw();
    }
}

/// Stderr held for one write: the line is erased now and redrawn when
/// this drops.
pub struct Held(Option<MutexGuard<'static, Option<State>>>);

/// Hold stderr for a write. Free when the display is off.
#[must_use]
pub fn hold() -> Held {
    if !on() {
        return Held(None);
    }
    let mut state = lock();
    if let Some(state) = state.as_mut() {
        state.clear();
    }
    Held(Some(state))
}

/// [`end`] for a panic hook, which must not wait on a lock its own thread
/// may hold: the display stops; its line is erased unless the lock is busy.
pub fn try_end() {
    if !ON.swap(false, Ordering::AcqRel) {
        return;
    }
    let mut state = match STATE.try_lock() {
        Ok(state) => state,
        Err(std::sync::TryLockError::Poisoned(state)) => state.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => return,
    };
    if let Some(state) = state.as_mut() {
        state.clear();
    }
    *state = None;
}

/// `eprintln!("{text}")` with stderr held. The text is formatted before the
/// lock is taken and a failed write panics after it is released, so a panic
/// never happens while the display is held.
pub fn eprint_line(text: &str) {
    if !on() {
        std::eprintln!("{text}");
        return;
    }
    let written = {
        let _held = hold();
        let mut err = std::io::stderr().lock();
        err.write_all(text.as_bytes())
            .and_then(|()| err.write_all(b"\n"))
    };
    if let Err(error) = written {
        panic!("failed printing to stderr: {error}");
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        if let Some(state) = self.0.as_mut().and_then(|state| state.as_mut()) {
            state.draw();
        }
    }
}

/// Apply a [`Sink::Remote`] line from a daemon to this process's display.
pub fn apply(line: &[u8]) {
    if !passes() {
        return;
    }
    let text = String::from_utf8_lossy(line);
    if text == "end" {
        pause();
        return;
    }
    let fields: Vec<&str> = text.split('\t').collect();
    let [stage, done, total, unit, from, to, eta] = fields[..] else {
        return;
    };
    let mut state = lock();
    let Some(state) = state.as_mut() else {
        return;
    };
    if stage.is_empty() {
        state.clear();
        state.paused = true;
        state.slot = 0;
        state.stage.clear();
        return;
    }
    if stage != state.stage {
        state.show(stage);
    }
    state.unit.clear();
    state.unit.push_str(unit);
    state.span = (from.parse().unwrap_or(0.0), to.parse().unwrap_or(1.0));
    state.remote_eta = eta.parse().ok().map(|eta| (eta, Instant::now()));
    DONE.store(done.parse().unwrap_or(0), Ordering::Relaxed);
    TOTAL.store(total.parse().unwrap_or(0), Ordering::Relaxed);
    state.draw();
}

impl State {
    fn enter(&mut self, label: &str) {
        self.show(label);
        self.nested.push((label.to_string(), self.stage_at));
        // A new pass is drawn at once, so a short build shows its passes too.
        self.draw();
    }

    fn show(&mut self, label: &str) {
        let now = Instant::now();
        self.close(now);
        let slot = place(label);
        self.slot = match slot {
            Some(slot) if slot <= self.stages => self.slot.max(slot),
            _ => self.slot,
        };
        self.stage.clear();
        self.stage.push_str(label);
        self.stage_at = now;
        self.unit.clear();
        self.span = (0.0, 1.0);
        self.paused = false;
        DONE.store(0, Ordering::Relaxed);
        TOTAL.store(0, Ordering::Relaxed);
        self.open(now);
    }

    /// The running segment ends at `now`.
    fn close(&mut self, now: Instant) {
        if let Some(Running { at, from, .. }) = self.current.take() {
            let segment = &mut self.segments[at];
            segment.secs += now.duration_since(from).as_secs_f64();
            segment.count = segment.count.max(TOTAL.load(Ordering::Relaxed));
        }
    }

    /// The segment of the pass and unit now shown starts at `now`.
    fn open(&mut self, now: Instant) {
        let key = format!("{}\t{}\t{}", self.compile, self.stage, self.unit);
        let at = if let Some(at) = self.segments.iter().position(|segment| segment.key == key) {
            at
        } else {
            self.segments.push(Segment {
                key,
                secs: 0.0,
                count: 0,
            });
            self.segments.len() - 1
        };
        let found = self.recorded.as_ref().and_then(|recorded| {
            let key = &self.segments[at].key;
            recorded.iter().position(|segment| &segment.key == key)
        });
        if let Some(found) = found {
            self.matched = self.matched.max(found + 1);
        }
        self.current = Some(Running {
            at,
            from: now,
            found,
            first: None,
        });
    }

    /// Seconds left: the recorded segments after the running one, and the
    /// rest of the running one. `None` with no history or between compiles.
    fn eta(&self, now: Instant) -> Option<f64> {
        let recorded = self.recorded.as_ref()?;
        let Running {
            at,
            from,
            found,
            first,
        } = self.current?;
        let elapsed = self.segments[at].secs + now.duration_since(from).as_secs_f64();
        let after = found.map_or(self.matched, |found| found + 1);
        let later: f64 = recorded
            .get(after..)
            .unwrap_or_default()
            .iter()
            .map(|segment| segment.secs)
            .sum();
        let own = rest(
            found.map(|found| (recorded[found].secs, recorded[found].count)),
            elapsed,
            DONE.load(Ordering::Relaxed),
            TOTAL.load(Ordering::Relaxed),
            first.map_or((0.0, u64::MAX), |(seen, done)| {
                (now.duration_since(seen).as_secs_f64(), done)
            }),
        );
        Some(later + own)
    }

    /// Write this run's segments over the history, through a temporary file,
    /// unless a compile failed or none ran.
    fn save(&mut self) {
        self.close(Instant::now());
        let Some(path) = self.path.as_ref() else {
            return;
        };
        if self.failed || self.segments.is_empty() {
            return;
        }
        let temp = path.with_extension(format!("tsv.{}", std::process::id()));
        let written = std::fs::write(&temp, render(&self.segments))
            .and_then(|()| std::fs::rename(&temp, path));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
    }

    fn clear(&mut self) {
        if self.shown {
            let mut err = std::io::stderr().lock();
            let _ = err.write_all(CLEAR).and_then(|()| err.flush());
            self.shown = false;
        }
    }

    fn draw(&mut self) {
        let done = DONE.load(Ordering::Relaxed);
        let total = TOTAL.load(Ordering::Relaxed);
        let now = Instant::now();
        if let Some(running) = self
            .current
            .as_mut()
            .filter(|running| running.first.is_none())
        {
            if done > 0 {
                running.first = Some((now, done));
            }
        }
        let eta = match self.remote_eta {
            Some((eta, at)) => Some(eta - now.duration_since(at).as_secs_f64()),
            None if self.paused => None,
            None => self.eta(now),
        };
        match &mut self.sink {
            Sink::Terminal { width } => {
                if self.paused || self.stage.is_empty() {
                    return;
                }
                let line = if let Some(steps) = &mut self.steps {
                    let count = (done, total, self.unit.as_str());
                    steps.line(self.slot, &self.stage, count, self.started.elapsed())
                } else {
                    line(
                        self.stages,
                        self.slot,
                        &self.stage,
                        (done, total, &self.unit),
                        self.span,
                        self.stage_at.elapsed(),
                        self.started.elapsed(),
                    )
                };
                let line = fit(line, eta.map(eta_text), *width);
                let mut err = std::io::stderr().lock();
                let _ = err
                    .write_all(CLEAR)
                    .and_then(|()| err.write_all(line.as_bytes()))
                    .and_then(|()| err.flush());
                self.shown = true;
            }
            Sink::Remote(send) => {
                let stage = if self.paused { "" } else { self.stage.as_str() };
                let snapshot = snapshot(stage, done, total, &self.unit, self.span, eta);
                if snapshot != self.sent {
                    send(&snapshot);
                    self.sent = snapshot;
                }
            }
        }
    }
}

/// A pass's 1-based place in [`STAGES`].
fn place(label: &str) -> Option<usize> {
    let label = if label == "codegen-llvm" {
        "codegen"
    } else {
        label
    };
    STAGES
        .iter()
        .position(|(name, _)| *name == label)
        .map(|at| at + 1)
}

/// What a daemon sends its client: the pass, its count and span, and the
/// eta in whole seconds (empty: none), by tabs.
fn snapshot(
    stage: &str,
    done: u64,
    total: u64,
    unit: &str,
    span: (f64, f64),
    eta: Option<f64>,
) -> Vec<u8> {
    let eta = eta.map_or(String::new(), |eta| format!("{:.0}", eta.max(0.0)));
    format!(
        "{stage}\t{done}\t{total}\t{unit}\t{}\t{}\t{eta}",
        span.0, span.1
    )
    .into_bytes()
}

/// The line with ` eta ~Ns` after it, cut to `width - 1` columns (0: no
/// limit); the eta is kept and the line before it cut.
fn fit(line: String, eta: Option<String>, width: usize) -> String {
    let tail = eta.map_or(String::new(), |eta| format!(" eta {eta}"));
    if width == 0 {
        return line + &tail;
    }
    let room = width.saturating_sub(1);
    let tail_len = tail.chars().count();
    if tail_len > room {
        return cut(&line, room);
    }
    let mut text = cut(&line, room - tail_len);
    text.push_str(&tail);
    text
}

/// What of `line` surely fits in `room` columns: a character beyond ASCII may take two.
fn cut(line: &str, room: usize) -> String {
    let mut left = room;
    line.chars()
        .take_while(|ch| {
            let wide = if ch.is_ascii() { 1 } else { 2 };
            let fits = left >= wide;
            left = left.saturating_sub(wide);
            fits
        })
        .collect()
}

/// The share of the bar done: the passes before `slot`, and the running
/// one's count within its span.
fn fraction(stages: usize, slot: usize, done: u64, total: u64, span: (f64, f64)) -> f64 {
    share(&STAGES[..stages.min(STAGES.len())], slot, done, total, span)
}

/// [`fraction`] of the passes or steps `weights`.
fn share(weights: &[(&str, u32)], slot: usize, done: u64, total: u64, span: (f64, f64)) -> f64 {
    let all: u32 = weights.iter().map(|(_, weight)| weight).sum();
    if slot == 0 || all == 0 {
        return 0.0;
    }
    let before: u32 = weights[..slot - 1].iter().map(|(_, weight)| weight).sum();
    let within = if total > 0 {
        let part = (done.min(total) as f64) / (total as f64);
        span.0 + (span.1 - span.0) * part
    } else {
        0.0
    };
    let own = f64::from(weights.get(slot - 1).map_or(0, |(_, weight)| *weight));
    ((f64::from(before) + own * within) / f64::from(all)).clamp(0.0, 1.0)
}

impl Steps {
    /// The progress line of a command of several steps.
    fn line(
        &mut self,
        slot: usize,
        label: &str,
        (done, total, unit): (u64, u64, &str),
        whole: Duration,
    ) -> String {
        let (part, all) = self.size;
        let share = share(&self.all, slot, part, all, (0.0, 1.0));
        self.most = self.most.max(share);
        let mut text = format!(
            "{} step {}/{} {label}",
            bar(self.most),
            slot.max(1),
            self.all.len()
        );
        if total > 0 {
            text.push_str(&format!(" {}/{total} {unit}", done.min(total)));
        }
        text.push_str(&format!(", {}", elapsed(whole)));
        if !self.now.is_empty() {
            text.push_str(&format!(": {}", self.now.join(", ")));
        }
        text
    }
}

/// `9s` under a minute, `1m 05s` from one, `2h 05m` from an hour.
#[must_use]
pub fn elapsed(time: Duration) -> String {
    match time.as_secs() {
        secs @ 0..60 => format!("{secs}s"),
        secs @ 60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        secs => format!("{}h {:02}m", secs / 3600, secs / 60 % 60),
    }
}

/// `[####----]  50%`.
fn bar(fraction: f64) -> String {
    // Cells are whole; the cast cannot lose more than the fraction's.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let filled = ((fraction * BAR as f64) as usize).min(BAR);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let percent = (fraction * 100.0) as u32;
    let (done, left) = ("#".repeat(filled), "-".repeat(BAR - filled));
    format!("[{done}{left}] {percent:>3}%")
}

/// The progress line, without the escape that starts it.
fn line(
    stages: usize,
    slot: usize,
    stage: &str,
    (done, total, unit): (u64, u64, &str),
    span: (f64, f64),
    stage_time: Duration,
    whole: Duration,
) -> String {
    let fraction = fraction(stages, slot, done, total, span);
    let mut text = format!("{} stage {}/{stages} {stage}", bar(fraction), slot.max(1));
    if total > 0 {
        text.push_str(&format!(" {}/{total}", done.min(total)));
        if !unit.is_empty() {
            text.push(' ');
            text.push_str(unit);
        }
    }
    text.push_str(&format!(
        " {:.1}s / {:.1}s",
        stage_time.as_secs_f64(),
        whole.as_secs_f64()
    ));
    text
}

#[cfg(test)]
mod tests {
    use super::{
        elapsed, eta_text, fit, fraction, line, parse, place, render, rest, Segment, Steps,
        CHECK_STAGES, STAGES,
    };
    use std::time::Duration;

    #[test]
    fn codegen_llvm_is_the_codegen_stage() {
        assert_eq!(place("codegen-llvm"), place("codegen"));
        assert_eq!(place("bodies"), Some(CHECK_STAGES));
        assert_eq!(place("std front"), None);
    }

    #[test]
    fn a_count_moves_the_bar_within_its_stage() {
        let n = STAGES.len();
        let slot = place("codegen").unwrap_or(0);
        let start = fraction(n, slot, 0, 33, (0.2, 1.0));
        let half = fraction(n, slot, 16, 32, (0.2, 1.0));
        let all = fraction(n, slot, 33, 33, (0.2, 1.0));
        assert!(start < half && half < all, "{start} {half} {all}");
        assert!((fraction(n, n, 1, 1, (0.0, 1.0)) - 1.0).abs() < 1e-9);
        assert!((fraction(CHECK_STAGES, CHECK_STAGES, 9, 9, (0.0, 1.0)) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_line_names_stage_count_and_times() {
        let slot = place("codegen").unwrap_or(0);
        let text = line(
            STAGES.len(),
            slot,
            "codegen-llvm",
            (12, 33, "units"),
            (0.2, 1.0),
            Duration::from_millis(3400),
            Duration::from_secs(41),
        );
        assert!(
            text.contains("stage 15/18 codegen-llvm 12/33 units 3.4s / 41.0s"),
            "{text}"
        );
        assert!(text.starts_with('['), "{text}");
        assert!(!text.contains('\n'), "{text}");
    }

    #[test]
    fn a_step_shows_its_count_and_what_it_works_on() {
        let mut steps = Steps {
            all: vec![("reading", 1), ("checking", 3)],
            now: vec!["`a`".into(), "`b`".into()],
            size: (1, 3),
            most: 0.0,
        };
        let count = (1, 4, "packages");
        let line = |steps: &mut Steps| steps.line(2, "checking", count, Duration::from_secs(65));
        assert_eq!(
            line(&mut steps),
            "[##########----------]  50% step 2/2 checking 1/4 packages, 1m 05s: `a`, `b`"
        );
        // Checked again.
        steps.size.0 = 0;
        assert!(line(&mut steps).contains(" 50% "));
        assert_eq!(elapsed(Duration::from_mins(125)), "2h 05m");
    }

    #[test]
    fn the_history_round_trips_and_a_corrupt_one_is_none() {
        let segments = vec![
            Segment {
                key: "0\tunwind analysis\t".into(),
                secs: 1.5,
                count: 0,
            },
            Segment {
                key: "0\tcodegen-llvm\tunits".into(),
                secs: 40.25,
                count: 32,
            },
        ];
        assert_eq!(parse(&render(&segments)), Some(segments));
        assert_eq!(parse(""), None);
        assert_eq!(parse("shiba-progress 1\n0\tbodies\t\tx\t3\n"), None);
        assert_eq!(parse("shiba-progress 1\n0\tbodies\t\t-1\t3\n"), None);
        assert_eq!(parse("shiba-progress 9\n"), None);
    }

    #[test]
    fn the_rest_of_a_segment() {
        let none = (0.0, u64::MAX);
        // No count: recorded minus elapsed, floored.
        assert!((rest(Some((10.0, 0)), 4.0, 0, 0, none) - 6.0).abs() < 1e-9);
        assert!(rest(Some((10.0, 0)), 14.0, 0, 0, none).abs() < 1e-9);
        // Too few items: the recorded time, scaled by the count.
        assert!((rest(Some((10.0, 10)), 1.0, 2, 20, (0.5, 1)) - 19.0).abs() < 1e-9);
        // Much faster than recorded (a reuse): its own rate.
        assert!((rest(Some((40.0, 32)), 1.0, 16, 32, none) - 1.0).abs() < 1e-9);
        // Past the recorded time: its own rate, from the first items on.
        assert!((rest(Some((4.0, 32)), 8.0, 16, 32, (4.0, 8)) - 8.0).abs() < 1e-9);
        // Like the recorded run: blended by the share done.
        let blend = rest(Some((32.0, 32)), 8.0, 8, 32, (2.0, 4));
        assert!(
            (blend - (0.75 * 24.0 + 0.25 * 12.0)).abs() < 1e-9,
            "{blend}"
        );
        // A steady rate twice the recorded pace: alone.
        assert!((rest(Some((64.0, 32)), 12.0, 8, 32, (2.0, 2)) - 8.0).abs() < 1e-9);
        // No record: its own rate.
        assert!((rest(None, 2.0, 4, 8, none) - 2.0).abs() < 1e-9);
    }

    #[test]
    fn the_eta_is_seconds_or_minutes_and_fits_the_width() {
        assert_eq!(eta_text(7.4), "~7s");
        assert_eq!(eta_text(59.4), "~59s");
        assert_eq!(eta_text(65.0), "~1m05s");
        assert_eq!(eta_text(-3.0), "~0s");
        let text = fit("x".repeat(100), Some("~1m05s".into()), 40);
        assert_eq!(text.chars().count(), 39);
        assert!(text.ends_with(" eta ~1m05s"), "{text}");
        assert_eq!(fit("abc".into(), None, 0), "abc");
        assert_eq!(fit("a\u{6f22}\u{5b57}b".into(), None, 5), "a\u{6f22}");
        assert_eq!(fit("abc".into(), Some("~3s".into()), 0), "abc eta ~3s");
    }
}
