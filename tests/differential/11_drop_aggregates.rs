struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
struct Pair {
    a: D,
    b: D,
}
impl Drop for Pair {
    fn drop(&mut self) {
        println!("drop pair");
    }
}
struct Plain {
    x: D,
    y: D,
}
enum E {
    One(D),
    Two(D, D),
    Zero,
}
fn main() {
    let _p = Pair { a: D("pa"), b: D("pb") };
    let _q = Plain { x: D("qx"), y: D("qy") };
    let _e1 = E::One(D("e1"));
    let _e2 = E::Two(D("e2a"), D("e2b"));
    let _e0 = E::Zero;
    let _arr = [D("arr0"), D("arr1")];
    let mut _v = Vec::new();
    _v.push(D("v0"));
    _v.push(D("v1"));
    _v.push(D("v2"));
    let _bx: Box<D> = Box::new(D("boxed"));
    let _t = (D("t0"), D("t1"));
    println!("end");
}
