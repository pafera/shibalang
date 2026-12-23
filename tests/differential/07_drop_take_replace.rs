use std::mem;
struct D(i32);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn main() {
    let mut o = Some(D(1));
    let t = o.take();
    println!("taken {}", t.is_some());
    drop(t);
    println!("after drop t");
    let mut a = D(2);
    let old = mem::replace(&mut a, D(3));
    println!("replaced {}", old.0);
    drop(old);
    println!("after drop old");
    let mut x = D(4);
    let mut y = D(5);
    mem::swap(&mut x, &mut y);
    println!("swapped {} {}", x.0, y.0);
    let mut s = Some(D(6));
    if let Some(d) = s.as_mut() {
        d.0 = 7;
    }
    let old = s.replace(D(8));
    println!("old is {}", old.as_ref().map_or(-1, |d| d.0));
    let mut v = Vec::new();
    v.push(D(9));
    v.push(D(10));
    let p = v.pop();
    println!("popped {}", p.as_ref().unwrap().0);
    v.clear();
    println!("cleared");
    let z = mem::take(&mut v);
    println!("{}", z.len());
    println!("end");
}
