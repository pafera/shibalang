//! Threads that convert files at the same time. Each makes its own `S`, since what holds
//! syntax trees cannot leave its thread.

use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::sync::{mpsc, Arc, Mutex, PoisonError};
use std::thread::{Builder, Scope};

/// As much as the main thread of `shibac` has: the code may nest deep.
const STACK: usize = 256 << 20;

type Job<'env, S> = Box<dyn FnOnce(&S) + Send + 'env>;

pub struct Pool<'env, S>(Option<mpsc::Sender<Job<'env, S>>>);

impl<'env, S: 'env> Pool<'env, S> {
    /// With no `threads`, all is done by the caller.
    pub fn new<'scope>(
        scope: &'scope Scope<'scope, 'env>,
        threads: usize,
        make: impl Fn() -> S + Clone + Send + 'env,
    ) -> Pool<'env, S> {
        let (send, jobs) = mpsc::channel::<Job<'env, S>>();
        let jobs = Arc::new(Mutex::new(jobs));
        let mut started = false;
        for _ in 0..threads {
            let (jobs, make) = (Arc::clone(&jobs), make.clone());
            let work = move || {
                let own = make();
                loop {
                    let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).recv();
                    let Ok(job) = job else {
                        return;
                    };
                    job(&own);
                }
            };
            started |= Builder::new()
                .stack_size(STACK)
                .spawn_scoped(scope, work)
                .is_ok();
        }
        Pool(started.then_some(send))
    }

    /// What `each` gives for each of `all`, in their order; `own` is the caller's `S`. With
    /// `alone` they are done one after the other.
    pub fn map<T: Send + 'env, R: Send + 'env>(
        &self,
        all: Vec<T>,
        own: &S,
        alone: bool,
        each: impl Fn(T, &S) -> R + Send + Sync + 'env,
    ) -> Vec<R> {
        let Some(jobs) = self.0.as_ref().filter(|_| !alone && all.len() > 1) else {
            return all.into_iter().map(|one| each(one, own)).collect();
        };
        let each = Arc::new(each);
        let (send, done) = mpsc::channel();
        let mut found: Vec<Option<R>> = Vec::new();
        for (at, one) in all.into_iter().enumerate() {
            found.push(None);
            let (each, send) = (Arc::clone(&each), send.clone());
            let job = move |own: &S| {
                let result = catch_unwind(AssertUnwindSafe(|| each(one, own)));
                let _ = send.send((at, result));
            };
            let _ = jobs.send(Box::new(job));
        }
        drop(send);
        for (at, result) in done {
            match result {
                Ok(result) => found[at] = Some(result),
                Err(panic) => resume_unwind(panic),
            }
        }
        (found.into_iter())
            .map(|one| one.expect("each job sends what it found"))
            .collect()
    }
}
