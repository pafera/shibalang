// `let (x, _) = t` moves t.0 only; t.1 drops with `t` at scope end.
struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn main() {
    let _e = D("e");
    let t = (D("t1"), D("t2"));
    let (x, _) = t;
    println!("moved {}", x.0);
    drop(x);
    println!("end");
}
