// `let`, `if let` and `match` on a place move only what they bind; the
// unbound parts stay in the source and drop with it.
struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
struct S {
    a: D,
    b: D,
    c: D,
}
struct Outer {
    inner: (D, D),
    tail: D,
}
fn tuple() {
    println!("-- tuple");
    let t = (D("t0"), D("t1"), D("t2"));
    let (x, _, z) = t;
    println!("bound {} {}", x.0, z.0);
    drop(z);
    println!("t.1 still {}", t.1 .0);
    println!("end tuple");
}
fn strukt() {
    println!("-- struct");
    let s = S { a: D("a"), b: D("b"), c: D("c") };
    let S { b, .. } = s;
    println!("bound {}", b.0);
    println!("s.a still {}", s.a.0);
    println!("end struct");
}
fn nested() {
    println!("-- nested");
    let o = Outer { inner: (D("i0"), D("i1")), tail: D("tail") };
    let Outer { inner: (_, y), .. } = o;
    println!("bound {}", y.0);
    println!("end nested");
}
fn wild() {
    println!("-- wild");
    let t = (D("w0"), D("w1"));
    let _ = t;
    println!("t whole {} {}", t.0 .0, t.1 .0);
    let _ = D("temp");
    println!("end wild");
}
fn if_let() {
    println!("-- if let");
    let o: (Option<D>, D) = (Some(D("some")), D("other"));
    if let (Some(v), _) = o {
        println!("got {}", v.0);
    }
    println!("o.1 still {}", o.1 .0);
    println!("end if let");
}
fn matches() {
    println!("-- match");
    let t = (D("m0"), D("m1"));
    match t {
        (_, m) => println!("arm {}", m.0),
    }
    println!("t.0 still {}", t.0 .0);
    let u = (D("u0"), D("u1"));
    match u {
        _ => println!("wild arm"),
    }
    println!("u whole {} {}", u.0 .0, u.1 .0);
    println!("end match");
}
fn main() {
    let _e = D("e");
    tuple();
    strukt();
    nested();
    wild();
    if_let();
    matches();
    println!("end");
}
