struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn main() {
    let _a = D("a");
    let _b = D("b");
    {
        let _c = D("c");
        let _d = D("d");
        println!("inner end");
    }
    let _ = D("underscore");
    let _e = D("e");
    let t = (D("t1"), D("t2"));
    let (x, y) = t;
    println!("{}", y.0);
    println!("moved {}", x.0);
    drop(x);
    println!("main end");
}
