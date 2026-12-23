// A panicking thread unwinds under the default `panic = "abort"`: its
// locals, captures and temporaries drop in Rust's order, its `Sender`
// disconnects, its `MutexGuard` is released and poisons the lock, and the
// process keeps running.
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;

static DROPS: AtomicUsize = AtomicUsize::new(0);

struct D(&'static str);

impl Drop for D {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
        println!("drop {}", self.0);
    }
}

trait Named {
    fn name(&self) -> &'static str;
}

impl Named for D {
    fn name(&self) -> &'static str {
        self.0
    }
}

/// Counts without printing: pool workers drop concurrently.
struct Quiet;

impl Drop for Quiet {
    fn drop(&mut self) {
        DROPS.fetch_add(1, Ordering::SeqCst);
    }
}

struct Pair {
    a: D,
    b: D,
}

enum Slot {
    Full(D),
    Empty,
}

fn boom(n: u32) -> u32 {
    if n > 2 {
        panic!("boom {}", n);
    }
    n
}

fn make(n: u32) -> D {
    boom(n);
    D("never")
}

fn deep(n: u32) -> u32 {
    let _frame = D("deep frame");
    if n == 0 {
        return boom(9);
    }
    deep(n - 1) + 1
}

fn main() {
    // Locals, a capture, a moved-out value, a partly moved struct.
    let captured = D("captured");
    let (tx, rx) = mpsc::channel::<u32>();
    let h = thread::spawn(move || {
        let _keep = &captured;
        let first = D("first");
        let pair = Pair { a: D("pair.a"), b: D("pair.b") };
        let moved = pair.a;
        drop(first);
        let _boxed: Box<dyn Named> = Box::new(D("boxed"));
        let v = vec![D("v0"), D("v1")];
        tx.send(1).unwrap();
        let _later = D("later");
        boom(v.len() as u32 + 1);
        drop(moved);
    });
    println!("joined err {}", h.join().is_err());
    println!("got {:?}", rx.recv());
    println!("then {:?}", rx.recv().is_err());

    // A partially built aggregate and a temporary.
    let h = thread::spawn(|| {
        let _t = (D("t0"), D("t1"), make(5));
    });
    println!("aggregate err {}", h.join().is_err());

    // A loop body and a match arm.
    let h = thread::spawn(|| {
        for i in 0..5u32 {
            let _iter = D("iter");
            let slot = if i % 2 == 0 { Slot::Full(D("full")) } else { Slot::Empty };
            match slot {
                Slot::Full(d) => {
                    let _arm = D("arm");
                    boom(i);
                    drop(d);
                }
                Slot::Empty => {}
            }
        }
    });
    println!("loop err {}", h.join().is_err());

    // Frames deeper down the stack, and a closure's environment.
    let env = D("closure env");
    let h = thread::spawn(move || {
        let f = move |n: u32| {
            let _e = &env;
            deep(n)
        };
        f(3)
    });
    println!("deep err {}", h.join().is_err());

    // A held lock is released and poisoned.
    let m = Arc::new(Mutex::new(0));
    let m2 = Arc::clone(&m);
    let h = thread::spawn(move || {
        let mut g = m2.lock().unwrap();
        *g += 1;
        boom(7);
    });
    println!("lock err {}", h.join().is_err());
    println!("poisoned {}", m.is_poisoned());

    // A pool of workers: one panics, the others finish.
    let (tx, rx) = mpsc::channel::<u32>();
    let mut hs = Vec::new();
    for i in 0..4u32 {
        let tx = tx.clone();
        hs.push(thread::spawn(move || {
            let _w = Quiet;
            if i == 2 {
                boom(i + 1);
            }
            tx.send(i).unwrap();
        }));
    }
    drop(tx);
    let mut errs = 0;
    for h in hs {
        if h.join().is_err() {
            errs += 1;
        }
    }
    let mut got: Vec<u32> = rx.iter().collect();
    got.sort();
    println!("pool {:?} errs {}", got, errs);
    println!("drops {}", DROPS.load(Ordering::SeqCst));
}
