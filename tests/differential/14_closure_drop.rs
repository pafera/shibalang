struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
impl D {
    fn name(&self) -> &'static str {
        self.0
    }
}
fn main() {
    let d = D("captured");
    let f = move || println!("using {}", d.name());
    f();
    f();
    println!("before drop f");
    drop(f);
    println!("after drop f");
    let e = D("once");
    let g = move || {
        let inner = e;
        println!("consumed {}", inner.0);
    };
    g();
    println!("after g");
    let h = D("byref");
    let k = || println!("peek {}", h.0);
    k();
    drop(k);
    println!("h alive {}", h.0);
}
