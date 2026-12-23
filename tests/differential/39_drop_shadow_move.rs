struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
struct Holder {
    a: D,
    b: Option<D>,
}
fn maybe(flag: bool) {
    let d = D("cond");
    if flag {
        drop(d);
        println!("dropped early");
    }
    println!("end maybe {}", flag);
}
fn main() {
    let x = D("first");
    let x = D("shadow");
    println!("shadowed {}", x.0);
    maybe(true);
    maybe(false);
    let mut h = Holder { a: D("ha"), b: Some(D("hb")) };
    let taken = h.b.take();
    println!("took {}", taken.is_some());
    h.a = D("ha2");
    println!("reassigned");
    let moved = h.a;
    println!("moved out {}", moved.0);
    let bx = Box::new(D("boxed"));
    let un = *bx;
    println!("unboxed {}", un.0);
    let tuple = (D("t0"), 5);
    let (t, n) = tuple;
    println!("{} {}", t.0, n);
    println!("end");
}
