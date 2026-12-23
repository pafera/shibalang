#[derive(Debug, Clone)]
struct S {
    v: Vec<i32>,
    n: i32,
}
fn bump(s: &mut S) {
    s.n += 1;
    s.v.push(s.n);
}
fn swap_first(a: &mut [i32], b: &mut [i32]) {
    std::mem::swap(&mut a[0], &mut b[0]);
}
fn longest<'a>(a: &'a str, b: &'a str) -> &'a str {
    if a.len() >= b.len() { a } else { b }
}
fn modify(v: &mut Vec<i32>) {
    for x in v.iter_mut() {
        *x *= 2;
    }
    v.push(0);
}
fn main() {
    let mut s = S { v: vec![], n: 0 };
    bump(&mut s);
    bump(&mut s);
    let c = s.clone();
    bump(&mut s);
    println!("{:?} {:?}", s, c);
    let mut a = [1, 2];
    let mut b = [3, 4];
    swap_first(&mut a, &mut b);
    println!("{:?} {:?}", a, b);
    println!("{}", longest("abc", "de"));
    let mut v = vec![1, 2, 3];
    modify(&mut v);
    println!("{:?}", v);
    let r = &mut v;
    r.push(9);
    let r2 = &mut *r;
    r2[0] = 100;
    println!("{:?}", v);
    let mut x = 5;
    let p = &mut x;
    *p += 1;
    let q = &*p;
    println!("{}", *q);
    let mut grid = vec![vec![0; 3]; 2];
    grid[1][1] = 5;
    for row in grid.iter_mut() {
        row[0] += 1;
    }
    println!("{:?}", grid);
    let mut t = (1, String::from("a"));
    t.1.push('b');
    t.0 += 1;
    println!("{:?}", t);
    let mut words = vec![String::from("a"), String::from("b")];
    for w in &mut words {
        w.push('!');
    }
    let first = words.first_mut().unwrap();
    first.insert(0, '>');
    println!("{:?}", words);
    let mut o = Some(String::from("x"));
    if let Some(s) = &mut o {
        s.push('y');
    }
    println!("{:?}", o);
    let cl = s.clone();
    let mut copy = cl;
    copy.n = 99;
    println!("{} {}", copy.n, s.n);
}
