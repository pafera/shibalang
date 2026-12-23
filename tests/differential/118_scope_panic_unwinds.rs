// A panic inside `thread::scope` unwinds the scoped thread; the scope
// joins every thread, then panics itself (on the spawning thread, here a
// spawned one, which unwinds in turn).
use std::sync::mpsc;
use std::thread;

struct D(&'static str);

impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn main() {
    let outer = thread::spawn(|| {
        let _held = D("outer local");
        let (tx, rx) = mpsc::channel::<u32>();
        let mut total = 0;
        thread::scope(|s| {
            let tx2 = tx.clone();
            s.spawn(move || {
                let _a = D("scoped a");
                tx2.send(1).unwrap();
                panic!("scoped");
            });
            s.spawn(|| {
                total = 10;
            });
        });
        drop(tx);
        println!("unreachable {} {:?}", total, rx.recv());
    });
    println!("outer err {}", outer.join().is_err());
    let mut n = 0;
    thread::scope(|s| {
        s.spawn(|| {
            n += 1;
        });
    });
    println!("n {}", n);
}
