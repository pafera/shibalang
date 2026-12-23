struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn early(n: i32) -> i32 {
    let _a = D("a");
    if n > 0 {
        let _b = D("b");
        return n;
    }
    let _c = D("c");
    -1
}
fn in_loop() {
    for i in 0..3 {
        let _d = D("loop");
        if i == 1 {
            break;
        }
        println!("iter {}", i);
    }
}
fn cont() {
    for i in 0..3 {
        let _d = D("cont");
        if i < 2 {
            continue;
        }
        println!("last");
    }
}
fn labeled() {
    'o: for _ in 0..2 {
        let _x = D("outer");
        loop {
            let _y = D("inner");
            break 'o;
        }
    }
}
fn main() {
    println!("{}", early(1));
    println!("{}", early(0));
    in_loop();
    cont();
    labeled();
}
