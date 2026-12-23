// `Option<T: Copy>` and `Result<T: Copy, E: Copy>` are `Copy`.
#[derive(Clone, Copy)]
struct Holder {
    a: Option<i32>,
    r: Result<u8, char>,
}

fn take(o: Option<i32>) -> i32 {
    o.unwrap_or(0)
}

fn main() {
    let a: Option<i32> = Some(1);
    let b = a;
    println!("{:?} {:?}", a, b);
    println!("{} {}", take(a), take(a));
    let r: Result<u8, char> = Ok(2);
    let s = r;
    println!("{:?} {:?}", r, s);
    let h = Holder { a, r };
    let g = h;
    println!("{:?} {:?} {:?} {:?}", h.a, g.a, h.r, g.r);
    let x = 5;
    let p: Option<&i32> = Some(&x);
    let q = p;
    println!("{:?} {:?}", p, q);
    let t = (a, r);
    let u = t;
    println!("{:?} {:?}", t, u);
}
