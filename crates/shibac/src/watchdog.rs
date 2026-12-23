//! Names a test that runs far longer than the rest, on stderr. Never
//! touches stdout, the report or a verdict.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

const DEFAULT_SECS: u64 = 60;
const DEFAULT_HARD_SECS: u64 = 600;

/// `SHIBA_TEST_WATCHDOG_SECS` (default 60); 0 disables.
pub fn threshold() -> Option<Duration> {
    let secs = match std::env::var("SHIBA_TEST_WATCHDOG_SECS") {
        Ok(text) => text.trim().parse().unwrap_or(DEFAULT_SECS),
        Err(_) => DEFAULT_SECS,
    };
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// `SHIBA_TEST_TIMEOUT_SECS` (default 600); 0 disables. Past it a test
/// is killed and fails.
pub fn hard_limit() -> Option<Duration> {
    let secs = match std::env::var("SHIBA_TEST_TIMEOUT_SECS") {
        Ok(text) => text.trim().parse().unwrap_or_else(|_| {
            eprintln!("shibac: SHIBA_TEST_TIMEOUT_SECS={text:?} is not whole seconds; using {DEFAULT_HARD_SECS}");
            DEFAULT_HARD_SECS
        }),
        Err(_) => DEFAULT_HARD_SECS,
    };
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// The tests running now: name, start, last warning.
pub struct Watchdog {
    limit: Duration,
    running: Mutex<BTreeMap<usize, (String, Instant, Instant)>>,
    done: Mutex<bool>,
    wake: Condvar,
}

impl Watchdog {
    pub fn new(limit: Duration) -> Self {
        Watchdog {
            limit,
            running: Mutex::new(BTreeMap::new()),
            done: Mutex::new(false),
            wake: Condvar::new(),
        }
    }

    pub fn start(&self, index: usize, name: &str) {
        let now = Instant::now();
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        running.insert(index, (name.to_string(), now, now));
    }

    pub fn finish(&self, index: usize) {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        running.remove(&index);
    }

    pub fn stop(&self) {
        *self.done.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.wake.notify_all();
    }

    /// Lines for tests over the limit since their last warning, then one
    /// listing every test still running past it.
    pub fn poll(&self, now: Instant) -> Vec<String> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        let mut lines = Vec::new();
        for (name, started, warned) in running.values_mut() {
            let elapsed = now.saturating_duration_since(*started);
            if elapsed >= self.limit && now.saturating_duration_since(*warned) >= self.limit {
                *warned = now;
                lines.push(format!(
                    "shibac: test {name} still running after {}s",
                    elapsed.as_secs()
                ));
            }
        }
        if !lines.is_empty() {
            let names: Vec<&str> = running
                .values()
                .filter(|(_, started, _)| now.saturating_duration_since(*started) >= self.limit)
                .map(|(name, _, _)| name.as_str())
                .collect();
            lines.push(format!("shibac: still running: {}", names.join(", ")));
        }
        lines
    }

    /// Poll until `stop`, printing to stderr; `stop` wakes it at once.
    pub fn watch(&self) {
        let mut done = self.done.lock().unwrap_or_else(PoisonError::into_inner);
        while !*done {
            let (guard, _) = self
                .wake
                .wait_timeout(done, Duration::from_millis(100))
                .unwrap_or_else(PoisonError::into_inner);
            done = guard;
            if *done {
                break;
            }
            for line in self.poll(Instant::now()) {
                eprintln!("{line}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_test_is_named_once_per_interval() {
        let dog = Watchdog::new(Duration::from_mins(1));
        dog.start(0, "p::slow");
        dog.start(1, "p::fast");
        let t0 = Instant::now();
        assert!(dog.poll(t0 + Duration::from_secs(59)).is_empty());
        dog.finish(1);
        let lines = dog.poll(t0 + Duration::from_secs(61));
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("p::slow") && lines[0].contains("61s"));
        assert!(lines[1].ends_with("still running: p::slow"));
        assert!(dog.poll(t0 + Duration::from_secs(90)).is_empty());
        assert_eq!(dog.poll(t0 + Duration::from_secs(122)).len(), 2);
        dog.finish(0);
        assert!(dog.poll(t0 + Duration::from_secs(500)).is_empty());
    }
}
