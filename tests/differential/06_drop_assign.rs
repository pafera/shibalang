struct D(i32);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
struct W {
    d: D,
    n: i32,
}
fn set(r: &mut D, v: i32) {
    *r = D(v);
}
fn main() {
    let mut a = D(1);
    a = D(2);
    println!("after reassign");
    set(&mut a, 3);
    println!("after set");
    let mut w = W { d: D(10), n: 0 };
    w.d = D(11);
    w.n += 1;
    println!("after field");
    let mut b = Box::new(D(20));
    *b = D(21);
    println!("after box");
    let mut v = Vec::new();
    v.push(D(30));
    v.push(D(31));
    v[1] = D(32);
    println!("after index");
    v[0] = D(33);
    println!("after index 0");
    let mut o = Some(D(40));
    o = None;
    println!("after option {}", o.is_none());
    let mut bb = Box::new(W { d: D(50), n: 1 });
    bb.d = D(51);
    println!("after boxed field");
    let r = &mut w;
    r.d = D(12);
    println!("after ref field");
    println!("end {}", a.0 + b.0 + v.len() as i32 + bb.n);
}
