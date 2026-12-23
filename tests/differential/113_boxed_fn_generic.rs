// `Box<dyn FnOnce()>`, `Box<dyn FnMut()>` and `Box<dyn Fn()>` satisfy
// generic `F: Fn*` bounds as in Rust (`Box<F>` implements the `Fn` traits):
// each closure runs as often as called and its captures drop exactly once.
// `&F`/`&mut F` meet the bounds `F` does; `Option::map`, `for_each`, `map`
// and `thread::scope` take them; `dyn F + Send` coerces to `dyn F`.
use std::sync::mpsc;
use std::thread;

struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn name(d: &D) -> &'static str {
    d.0
}

fn consume(d: D) {
    println!("consume {}", d.0);
}

fn run<F: FnOnce()>(f: F) {
    f()
}

fn twice<F: FnMut()>(mut f: F) {
    f();
    f();
}

fn by_mut<F: FnMut()>(f: &mut F) {
    f();
}

fn by_ref<F: Fn() -> i32>(f: &F) -> i32 {
    f() * 10
}

fn shared<F: Fn() -> i32>(f: F) -> i32 {
    f() + f()
}

fn apply<F: FnOnce(i32) -> String>(f: F, n: i32) -> String {
    f(n)
}

fn keep<F: FnOnce()>(f: F) {
    println!("kept, not called");
    drop(f);
}

fn call_ref<F: Fn(i32) -> i32>(f: &F, x: i32) -> i32 {
    f(x)
}

fn call_val<F: Fn(i32) -> i32>(f: F, x: i32) -> i32 {
    f(x)
}

fn twice_sum<F: FnMut() -> usize>(mut f: F) -> usize {
    f() + f()
}

fn id<F: Fn(i32) -> i32>(f: F) -> F {
    f
}

fn apply_all<F: Fn(i32) -> i32>(fs: &[F], x: i32) -> Vec<i32> {
    fs.iter().map(|f| f(x)).collect()
}

fn std_generics() {
    println!("-- std generics, references, re-boxing");
    let d = D("map");
    let add: Box<dyn Fn(i32) -> i32> = Box::new(move |x| x + i32::try_from(name(&d).len()).unwrap());
    let o = Some(4).map(add);
    println!("{:?}", o);

    let d = D("map none");
    let add: Box<dyn FnOnce(i32) -> i32> = Box::new(move |x| x + i32::try_from(name(&d).len()).unwrap());
    let o: Option<i32> = None.map(add);
    println!("{:?}", o);

    let d = D("each");
    let mut total = 0;
    {
        let each: Box<dyn FnMut(i32) + '_> = Box::new(|x| {
            total += x + i32::try_from(name(&d).len()).unwrap();
        });
        (1..4).for_each(each);
    }
    println!("total {}", total);
    drop(d);

    let d = D("vec");
    let fs: Vec<Box<dyn Fn(i32) -> i32>> = vec![
        Box::new(|x| x + 1),
        Box::new(move |x| x * i32::try_from(name(&d).len()).unwrap()),
    ];
    for f in &fs {
        println!("ref {}", call_ref(f, 5));
        println!("val {}", call_val(f, 6));
    }
    for f in fs.iter() {
        let r: &dyn Fn(i32) -> i32 = &**f;
        println!("dyn {}", call_ref(&r, 7));
        println!("dynval {}", call_val(r, 8));
    }
    drop(fs);

    let d = D("send");
    let s: Box<dyn FnOnce() + Send> = Box::new(move || println!("ran {}", name(&d)));
    let plain: Box<dyn FnOnce()> = s;
    plain();

    let d = D("spawn");
    let s: Box<dyn FnOnce() + Send> = Box::new(move || println!("ran {}", name(&d)));
    thread::spawn(s).join().unwrap();

    let d = D("uncalled");
    let s: Box<dyn Fn() + Send> = Box::new(move || println!("ran {}", name(&d)));
    let _o = Some(1).map(|_| ());
    drop(s);
}

fn by_reference() {
    println!("-- by reference");
    let d = D("mutref");
    let mut n = 0;
    let mut m: Box<dyn FnMut() -> usize> = Box::new(move || {
        n += 1;
        n + name(&d).len()
    });
    println!("twice &mut {}", twice_sum(&mut m));
    println!("twice &mut &mut {}", twice_sum(&mut &mut m));
    println!("direct {}", m());
    drop(m);

    let d = D("id");
    let f: Box<dyn Fn(i32) -> i32> = Box::new(move |x| x * i32::try_from(name(&d).len()).unwrap());
    let g = id(f);
    println!("id {}", g(3));
    let r = id(&g);
    println!("id ref {}", r(4));
    let v: Vec<i32> = (1..4).map(&g).collect();
    println!("map ref {:?}", v);
    let v: Vec<i32> = (1..4).map(g).collect();
    println!("map {:?}", v);

    let d1 = D("vec a");
    let d2 = D("vec b");
    let fs: Vec<Box<dyn Fn(i32) -> i32>> = vec![
        Box::new(move |x| x + i32::try_from(name(&d1).len()).unwrap()),
        Box::new(move |x| x * i32::try_from(name(&d2).len()).unwrap()),
    ];
    println!("all {:?}", apply_all(&fs, 2));
    let refs: Vec<&dyn Fn(i32) -> i32> = vec![&*fs[0], &*fs[1]];
    println!("all dyn {:?}", apply_all(&refs, 3));
    drop(refs);
    drop(fs);

    let d = D("scoped");
    let f: Box<dyn Fn() -> usize + Send + Sync> = Box::new(move || name(&d).len());
    thread::scope(|s| {
        let a = s.spawn(&f);
        let b = s.spawn(&f);
        println!("scoped {}", a.join().unwrap() + b.join().unwrap());
    });
    let o: Option<Box<dyn Fn() -> usize + Send + Sync>> = Some(f);
    println!("opt {:?}", o.map(|f| f()));
}

fn main() {
    let d = D("once");
    let once: Box<dyn FnOnce()> = Box::new(move || consume(d));
    run(once);

    let d = D("fnmut");
    let mut n = 0;
    let mut m: Box<dyn FnMut()> = Box::new(move || {
        n += 1;
        println!("{} {}", name(&d), n);
    });
    by_mut(&mut m);
    twice(m);

    let d = D("fn");
    let f: Box<dyn Fn() -> i32> = Box::new(move || i32::try_from(name(&d).len()).unwrap());
    println!("{}", by_ref(&f));
    println!("{}", shared(f));

    let d = D("fn as once");
    let g: Box<dyn Fn()> = Box::new(move || println!("g {}", name(&d)));
    run(g);
    let d = D("fnmut as once");
    let h: Box<dyn FnMut()> = Box::new(move || println!("h {}", name(&d)));
    run(h);

    let suffix = String::from("!");
    let a: Box<dyn FnOnce(i32) -> String> = Box::new(move |n: i32| format!("{}{}", n, suffix));
    println!("{}", apply(a, 7));

    let u = D("unused");
    let unused: Box<dyn FnOnce()> = Box::new(move || consume(u));
    keep(unused);

    let (tx, rx) = mpsc::channel();
    let d = D("spawned");
    let sent: Box<dyn FnOnce() -> usize + Send> = Box::new(move || {
        tx.send(name(&d).len()).unwrap();
        7
    });
    println!("joined {}", thread::spawn(sent).join().unwrap());
    println!("got {}", rx.recv().unwrap());

    std_generics();
    by_reference();
    println!("end");
}
