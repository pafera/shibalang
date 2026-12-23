// A field of a temporary whose type implements `Drop` is read and
// borrowed in place; the temporary drops once, at the end of its statement.
struct D(String, u32);
impl Drop for D {
    fn drop(&mut self) { println!("drop D {}", self.0); }
}
struct S { name: String, tag: u32 }
impl Drop for S {
    fn drop(&mut self) { println!("drop S {}", self.name); }
}
struct P { name: String, inner: D }
// The rest of a partly moved value drops: every field left, not the first.
struct Q { a: D, name: String, z: D, t: (D, String, D) }
fn q(tag: &str) -> Q {
    let d = |s: &str| D(format!("{}{}", tag, s), 0);
    Q { a: d("a"), name: tag.to_string(), z: d("z"), t: (d("t0"), String::from("m"), d("t2")) }
}
fn k(tag: &str, n: u32) -> D { println!("k {}", tag); D(String::from(tag), n) }
fn make() -> S { S { name: String::from("made"), tag: 3 } }
fn plain() -> P { P { name: String::from("plain"), inner: D(String::from("in"), 9) } }
fn main() {
    let a = D(String::from("one"), 1).0.clone();
    println!("a {}", a);
    let n = make().name.len();
    println!("n {}", n);
    let b = S { name: String::from("lit"), tag: 2 }.name.clone();
    println!("b {}", b);
    let pn = plain().name;
    println!("pn {}", pn);
    let pi = plain().inner.0.len();
    println!("pi {}", pi);
    let v = vec![make(), make()];
    println!("v {}", v[0].name.len());
    match make().name.as_str() { "made" => println!("matched"), _ => println!("no") }
    for c in make().name.chars().take(2) { println!("c {}", c); }
    println!("tag+ {}", make().tag + D(String::from("x"), 1).1);
    let s: &str = &plain().name;
    println!("s {}", s);
    let qn = q("tmp").name;
    println!("qn {}", qn);
    let local = q("loc");
    let ln = local.name;
    let lm = local.t.1;
    println!("ln {} {}", ln, lm);
    for i in 0..3u32 {
        match i {
            n if k("g1", 1).1 > n => println!("arm1 {}", n),
            n if { let t = k("g2", 2); t.1 > n } => println!("arm2 {}", n),
            _ => println!("other"),
        }
    }
    println!("end");
}
