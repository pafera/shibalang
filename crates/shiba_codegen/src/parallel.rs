//! Compiling held-back bodies on several threads.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::{Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

use cranelift_codegen::ir::{Function, InstructionData};
use cranelift_module::FuncId;
use rustc_hash::FxHashMap;

use crate::inline::callee;

/// Stack for each worker: Cranelift's passes may recurse on big bodies.
const WORKER_STACK: usize = 64 << 20;

/// `work` applied to each of `funcs`, which are in bottom-up order, on up to
/// `threads` threads; results in the same order. Each runs once the earlier
/// functions it calls are done, and is given their first results through
/// a lookup that, like a serial pass, names none at or after it.
pub(crate) fn bottom_up_map<R, W>(
    funcs: Vec<(FuncId, Function)>,
    threads: usize,
    work: W,
) -> Vec<(FuncId, R)>
where
    R: Send,
    W: for<'s> Fn(
            FuncId,
            Function,
            &dyn Fn(FuncId) -> Option<&'s Function>,
        ) -> (Option<Function>, R)
        + Sync,
{
    let n = funcs.len();
    let index: FxHashMap<FuncId, usize> = funcs
        .iter()
        .enumerate()
        .map(|(at, (id, _))| (*id, at))
        .collect();
    let small: Vec<OnceLock<Option<Function>>> = (0..n).map(|_| OnceLock::new()).collect();
    let lookup = |at: usize, id: FuncId| {
        let &done = index.get(&id).filter(|&&done| done < at)?;
        small[done].get()?.as_ref()
    };
    let threads = threads.min(n);
    if threads <= 1 {
        return funcs
            .into_iter()
            .enumerate()
            .map(|(at, (id, func))| {
                let (body, result) = work(id, func, &|callee| lookup(at, callee));
                let _ = small[at].set(body);
                (id, result)
            })
            .collect();
    }
    // Each function's earlier callees, and who waits on it.
    let mut waiting = vec![0usize; n];
    let mut dependents: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (at, (_, func)) in funcs.iter().enumerate() {
        let mut deps: Vec<usize> = Vec::new();
        for block in func.layout.blocks() {
            for inst in func.layout.block_insts(block) {
                if let InstructionData::Call { func_ref, .. } = func.dfg.insts[inst] {
                    if let Some(&dep) = callee(func, func_ref).and_then(|id| index.get(&id)) {
                        if dep < at && !deps.contains(&dep) {
                            deps.push(dep);
                        }
                    }
                }
            }
        }
        waiting[at] = deps.len();
        for dep in deps {
            dependents[dep].push(at);
        }
    }
    let ids: Vec<FuncId> = funcs.iter().map(|(id, _)| *id).collect();
    let inputs: Vec<Mutex<Option<Function>>> = funcs
        .into_iter()
        .map(|(_, func)| Mutex::new(Some(func)))
        .collect();
    let outputs: Vec<Mutex<Option<R>>> = (0..n).map(|_| Mutex::new(None)).collect();
    let ready: BinaryHeap<Reverse<usize>> =
        (0..n).filter(|&at| waiting[at] == 0).map(Reverse).collect();
    let state = Mutex::new(State {
        ready,
        waiting,
        done: 0,
        failed: false,
    });
    let wake = Condvar::new();
    let run = || {
        // A panicking worker stops the others rather than leaving them waiting.
        let _guard = Guard {
            state: &state,
            wake: &wake,
        };
        loop {
            let at = {
                let mut state = lock(&state);
                loop {
                    if state.failed || state.done == n {
                        return;
                    }
                    if let Some(Reverse(at)) = state.ready.pop() {
                        break at;
                    }
                    state = wake.wait(state).unwrap_or_else(PoisonError::into_inner);
                }
            };
            let Some(func) = lock(&inputs[at]).take() else {
                continue;
            };
            let (body, result) = work(ids[at], func, &|callee| lookup(at, callee));
            let _ = small[at].set(body);
            *lock(&outputs[at]) = Some(result);
            let mut state = lock(&state);
            state.done += 1;
            for &next in &dependents[at] {
                state.waiting[next] -= 1;
                if state.waiting[next] == 0 {
                    state.ready.push(Reverse(next));
                }
            }
            wake.notify_all();
        }
    };
    std::thread::scope(|scope| {
        let workers: Vec<_> = (0..threads)
            .filter_map(|_| {
                std::thread::Builder::new()
                    .stack_size(WORKER_STACK)
                    .spawn_scoped(scope, run)
                    .ok()
            })
            .collect();
        if workers.is_empty() {
            run();
        }
        for worker in workers {
            if let Err(panic) = worker.join() {
                std::panic::resume_unwind(panic);
            }
        }
    });
    ids.into_iter()
        .zip(outputs)
        .filter_map(|(id, output)| {
            let result = output
                .into_inner()
                .unwrap_or_else(PoisonError::into_inner)?;
            Some((id, result))
        })
        .collect()
}

struct State {
    ready: BinaryHeap<Reverse<usize>>,
    waiting: Vec<usize>,
    done: usize,
    failed: bool,
}

struct Guard<'a> {
    state: &'a Mutex<State>,
    wake: &'a Condvar,
}

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            lock(self.state).failed = true;
            self.wake.notify_all();
        }
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
