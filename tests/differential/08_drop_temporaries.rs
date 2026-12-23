struct D(i32);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
impl D {
    fn val(&self) -> i32 {
        self.0
    }
}
fn make(n: i32) -> D {
    D(n)
}
fn main() {
    match make(1).val() {
        1 => println!("in arm"),
        _ => println!("other"),
    }
    println!("after match");
    let n = make(2).val() + make(3).val();
    println!("n {}", n);
    if make(4).val() == 4 {
        println!("in if");
    }
    println!("after if");
    make(5);
    println!("after stmt");
    let _ = make(6);
    println!("after underscore");
    let _keep = make(7);
    let l = make(8).val();
    println!("l {}", l);
    while make(9).val() < 0 {}
    println!("after while");
    let mut v = Vec::new();
    v.push(make(10));
    v.push(make(11));
    println!("len {}", v.len());
    let s = match v.len() {
        2 => make(12),
        _ => make(13),
    };
    println!("s {}", s.0);
}
