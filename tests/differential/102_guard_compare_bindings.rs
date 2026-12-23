use std::cmp::Ordering;
fn f(o: Option<i32>) -> &'static str { match o { Some(n) if n > 3 => "big", Some(n) if n == 3 => "three", Some(_) => "small", None => "none" } }
fn s(o: Option<String>) -> &'static str { match o { Some(s) if s == "x" => "x", Some(s) if s.as_str() == "y" => "y", Some(s) if s < "m".to_string() => "lt", _ => "other" } }
fn t(p: (i32, i32)) -> &'static str { match p { (a, b) if a.cmp(&b) == Ordering::Less => "less", (a, b) if a == b => "eq", _ => "gt" } }
fn m(o: &mut Option<i32>) -> i32 { match o { Some(n) if *n > 3 => { *n += 1; *n } Some(n) if n == &mut 2 => { *n = 9; *n } _ => 0 } }
fn fl(x: f64) -> &'static str { match Some(x) { Some(v) if v > 1.5 => "hi", Some(v) if v == 0.5 => "half", Some(v) if v.partial_cmp(&1.0) == Some(Ordering::Equal) => "one", _ => "lo" } }
fn c(x: char) -> &'static str { match Some(x) { Some(c) if c == 'a' => "a", Some(c) if c > 'm' => "late", Some(c) if c.cmp(&'b') == Ordering::Equal => "b", _ => "?" } }
fn b(x: bool) -> &'static str { match Some(x) { Some(v) if v == true => "t", Some(v) if !v => "f", _ => "?" } }
fn r(o: &Option<String>) -> &'static str { match o { Some(s) if s == "x" => "x", Some(s) if s.cmp(&"z".to_string()) == Ordering::Less => "lt", _ => "o" } }
fn main() {
    println!("{} {} {} {}", f(Some(5)), f(Some(3)), f(Some(1)), f(None));
    println!("{} {} {} {}", s(Some("x".into())), s(Some("y".into())), s(Some("a".into())), s(Some("z".into())));
    println!("{} {} {}", t((1, 2)), t((2, 2)), t((3, 2)));
    let mut a = Some(5); let mut b2 = Some(2); let mut c2 = Some(0);
    println!("{} {} {} {:?} {:?}", m(&mut a), m(&mut b2), m(&mut c2), a, b2);
    println!("{} {} {} {}", fl(2.0), fl(0.5), fl(1.0), fl(0.1));
    println!("{} {} {} {}", c('a'), c('z'), c('b'), c('c'));
    println!("{} {}", b(true), b(false));
    println!("{} {} {}", r(&Some("x".into())), r(&Some("a".into())), r(&Some("zz".into())));
}
