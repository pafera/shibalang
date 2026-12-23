// `rest @ ..` binds `[T; N-k]` on a by-value array, `&[T; N-k]` on
// `&[T; N]` and `&[T]` on a slice, as in Rust.
struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn sum<const N: usize>(a: [i32; N]) -> i32 {
    let mut s = 0;
    for x in a {
        s += x;
    }
    s
}
fn by_value() {
    println!("-- by value");
    let arr = [1, 2, 3, 4, 5];
    let [first, rest @ ..] = arr;
    let r: [i32; 4] = rest;
    println!("{} {} {}", first, r.len(), sum(r));
    let [a, mid @ .., z] = arr;
    let m: [i32; 3] = mid;
    println!("{} {:?} {}", a, m, z);
    let [x, y, empty @ ..] = [7, 8];
    let e: [i32; 0] = empty;
    println!("{} {} {}", x, y, e.len());
    match [10, 20, 30] {
        [h, t @ ..] => println!("{} {:?}", h, t),
    }
}
fn by_ref() {
    println!("-- by ref");
    let arr = [1, 2, 3, 4];
    let [first, rest @ ..] = &arr;
    let r: &[i32; 3] = rest;
    println!("{} {:?}", first, r);
    let mut m = [1, 2, 3];
    if let [_, tail @ ..] = &mut m {
        let t: &mut [i32; 2] = tail;
        t[0] = 20;
        t[1] = 30;
    }
    println!("{:?}", m);
}
fn slice() {
    println!("-- slice");
    let v = vec![1, 2, 3, 4];
    let s: &[i32] = &v;
    match s {
        [a, rest @ ..] => {
            let r: &[i32] = rest;
            println!("{} {:?}", a, r);
        }
        [] => println!("empty"),
    }
    if let [init @ .., last] = s {
        println!("{:?} {}", init, last);
    }
}
fn drops() {
    println!("-- drops");
    let arr = [D("d0"), D("d1"), D("d2"), D("d3")];
    let [a, rest @ .., z] = arr;
    println!("bound {} {}", a.0, z.0);
    drop(z);
    let [r1, r2] = rest;
    drop(r2);
    println!("r1 {}", r1.0);
    let refs = [D("e0"), D("e1"), D("e2")];
    let [h, t @ ..] = &refs;
    println!("by ref {} {}", h.0, t[1].0);
    println!("end drops");
}
fn main() {
    by_value();
    by_ref();
    slice();
    drops();
    println!("end");
}
