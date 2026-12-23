struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn parse(s: &str) -> Result<i32, String> {
    s.parse::<i32>().map_err(|_| format!("bad {}", s))
}
fn sum(a: &str, b: &str) -> Result<i32, String> {
    let _g = D("guard");
    let x = parse(a)?;
    let _h = D("second");
    let y = parse(b)?;
    Ok(x + y)
}
fn opt(v: &[i32]) -> Option<i32> {
    let _g = D("opt");
    let f = v.first()?;
    let l = v.last()?;
    Some(f + l)
}
fn main() {
    println!("{:?}", sum("1", "2"));
    println!("{:?}", sum("x", "2"));
    println!("{:?}", sum("1", "y"));
    println!("{:?}", opt(&[1, 2, 3]));
    println!("{:?}", opt(&[]));
}
