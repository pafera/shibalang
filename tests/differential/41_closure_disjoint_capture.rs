// Edition 2021: a `move` closure using only `d.0` (Copy) leaves `d` alone.
struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn main() {
    let d = D("captured");
    let f = move || println!("using {}", d.0);
    f();
    drop(f);
    println!("after drop f");
}
