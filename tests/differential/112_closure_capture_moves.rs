// A capture an outer closure moves on (into a nested closure, a call,
// a struct, a Vec, its result, one branch) is the outer closure's no more:
// the outer closure is `FnOnce` and each value drops exactly once, however
// the outer closure is called (generic `FnOnce`, `Box<dyn …>`, struct field,
// `impl FnOnce`, threads, `Option::take`) or if it is never called.
use std::sync::{mpsc, Arc};
use std::thread;

struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

struct W {
    d: D,
}

struct P {
    a: D,
    b: D,
}

struct Holder<F> {
    f: F,
}

fn consume(d: D) {
    println!("consume {}", d.0);
}

fn run<F: FnOnce()>(f: F) {
    f()
}

fn get<F: FnOnce() -> D>(f: F) -> D {
    f()
}

fn twice<F: FnMut()>(mut f: F) {
    f();
    f();
}

fn shared<F: Fn()>(f: F) {
    f();
    f();
}

fn make(d: D) -> impl FnOnce() {
    move || {
        let inner = move || consume(d);
        println!("made outer");
        inner();
    }
}

fn nested_closure() {
    println!("-- nested closure");
    let d = D("a");
    run(move || {
        let inner = move || {
            let x = d;
            println!("inner {}", x.0);
        };
        println!("built");
        inner();
        println!("called");
    });
    let e = D("e");
    run(move || {
        let inner = move || consume(e);
        drop(inner);
        println!("inner dropped uncalled");
    });
    let f = D("f");
    run(move || {
        let inner = || consume(f);
        inner();
    });
    println!("end");
}

fn arc_counts() {
    println!("-- arc counts");
    let shared = Arc::new(5);
    let mut store: Vec<Box<dyn FnOnce()>> = Vec::new();
    let c = shared.clone();
    store.push(Box::new(move || println!("direct {}", c)));
    println!("direct: {}", Arc::strong_count(&shared));
    let c = shared.clone();
    let s = &mut store;
    run(move || s.push(Box::new(move || println!("nested {}", *c))));
    println!("nested: {}", Arc::strong_count(&shared));
    for f in store {
        f();
    }
    println!("after: {}", Arc::strong_count(&shared));
}

fn callers() {
    println!("-- callers");
    let d = D("box once");
    let b: Box<dyn FnOnce()> = Box::new(move || {
        let inner = move || consume(d);
        inner();
    });
    b();
    let d = D("box fn");
    let b: Box<dyn Fn()> = Box::new(move || {
        let inner = || println!("ref {}", d.0);
        inner();
    });
    b();
    b();
    drop(b);
    let d = D("box fnmut");
    let mut n = 0;
    let mut b: Box<dyn FnMut()> = Box::new(move || {
        n += 1;
        let inner = || println!("ref {} {}", d.0, n);
        inner();
    });
    b();
    b();
    drop(b);
    let d = D("fn bound");
    shared(move || {
        let inner = || println!("ref {}", d.0);
        inner();
    });
    let mut v = vec![1];
    twice(|| {
        let mut push = || v.push(2);
        push();
    });
    println!("{:?}", v);
    let d = D("field");
    let h = Holder {
        f: move || {
            let inner = move || consume(d);
            inner();
        },
    };
    println!("stored");
    (h.f)();
    let f = make(D("impl"));
    println!("made");
    f();
    let d = D("option");
    let mut slot = Some(move || {
        let inner = move || consume(d);
        inner();
    });
    let f = slot.take().unwrap();
    f();
    println!("none {}", slot.is_none());
}

fn threads() {
    println!("-- threads");
    let a = Arc::new(D("arc"));
    let (tx, rx) = mpsc::channel();
    let c = a.clone();
    let h = thread::spawn(move || {
        let cb: Box<dyn FnOnce() + Send> = Box::new(move || {
            tx.send(c.0.len()).unwrap();
        });
        cb
    });
    let cb = h.join().unwrap();
    println!("count {}", Arc::strong_count(&a));
    cb();
    println!("count {}", Arc::strong_count(&a));
    println!("got {}", rx.recv().unwrap());
    println!("closed {}", rx.recv().is_err());
    let d = D("scoped");
    thread::scope(|s| {
        s.spawn(move || {
            let inner = move || consume(d);
            inner();
        });
    });
    println!("scope end");
}

fn inner_uses(flag: bool) {
    println!("-- inner uses {}", flag);
    let d = D("call");
    run(move || {
        consume(d);
        println!("after call");
    });
    let d = D("struct");
    run(move || {
        let w = W { d };
        println!("w {}", w.d.0);
    });
    let d = D("vec");
    let mut v = Vec::new();
    run(|| v.push(d));
    println!("vec len {}", v.len());
    drop(v);
    let r = get(move || D("returned"));
    println!("got {}", r.0);
    let d = D("if");
    let e = D("match");
    run(move || {
        if flag {
            consume(d);
        }
        match flag {
            false => consume(e),
            true => println!("keep match"),
        }
        println!("branches done");
    });
    let d = D("loop");
    run(move || {
        let mut i = 0;
        loop {
            i += 1;
            if i == 3 {
                consume(d);
                break;
            }
        }
        println!("after loop");
    });
    let mut store: Vec<Box<dyn FnOnce()>> = Vec::new();
    let d = D("nested if");
    run(|| {
        if flag {
            store.push(Box::new(move || consume(d)));
        }
    });
    println!("stored {}", store.len());
    drop(store);
    println!("end {}", flag);
}

fn parts() {
    println!("-- parts");
    let p = P { a: D("pa"), b: D("pb") };
    let t = (D("t0"), D("t1"));
    run(move || {
        consume(p.a);
        consume(t.1);
        println!("inside");
    });
    let q = P { a: D("qa"), b: D("qb") };
    run(move || {
        let inner = move || consume(q.a);
        println!("b still {}", q.b.0);
        inner();
        println!("closure end");
    });
    println!("end");
}

fn shadowed() {
    println!("-- shadowed");
    let d = D("first");
    run(move || {
        consume(d);
        let d = D("second");
        println!("shadow {}", d.0);
    });
    let mut e = D("old");
    run(move || {
        let inner = move || consume(e);
        inner();
    });
    e = D("new");
    println!("reassigned {}", e.0);
}

fn levels() {
    println!("-- three levels");
    let d = D("deep");
    run(move || {
        run(move || {
            let inner = move || consume(d);
            println!("level 2");
            inner();
        });
        println!("level 1");
    });
    let e = D("stored deep");
    let mut v: Vec<Box<dyn FnOnce()>> = Vec::new();
    run(|| {
        run(|| {
            v.push(Box::new(move || consume(e)));
        });
    });
    println!("stored {}", v.len());
    for f in v {
        f();
    }
}

fn by_ref_and_unused() {
    println!("-- by ref, unused");
    let d = D("borrowed");
    run(move || {
        let inner = || println!("ref {}", d.0);
        inner();
        inner();
        println!("still own {}", d.0);
    });
    let a = D("ua");
    let b = D("ub");
    let f = move || {
        let inner = move || consume(a);
        inner();
        println!("{}", b.0);
    };
    println!("made, not called");
    drop(f);
    let e = D("non-move outer");
    let f = || {
        let inner = move || consume(e);
        inner();
    };
    f();
}

fn copies() {
    println!("-- copies");
    let n = 5;
    let s = String::from("s");
    let r = &s;
    let t: (i32, &str) = (1, "x");
    run(move || {
        let inner = move || println!("{} {} {}", n, r, t.1);
        inner();
        inner();
        println!("{} {}", n, r);
    });
    let call = move || {
        let mut m = n;
        let mut inc = move || {
            m += 1;
            m
        };
        println!("{}", inc());
    };
    shared(call);
    println!("{} {}", n, s);
}

fn main() {
    nested_closure();
    arc_counts();
    callers();
    threads();
    inner_uses(true);
    inner_uses(false);
    parts();
    shadowed();
    levels();
    by_ref_and_unused();
    copies();
}
