fn make_adder(n: i32) -> impl Fn(i32) -> i32 {
    move |x| x + n
}
fn make_counter() -> impl FnMut() -> u32 {
    let mut c = 0;
    move || {
        c += 1;
        c
    }
}
fn apply<F: Fn(i32) -> i32>(f: F, v: i32) -> i32 {
    f(v)
}
fn apply_box(f: Box<dyn Fn(i32) -> i32>, v: i32) -> i32 {
    f(v)
}
fn call_once<F: FnOnce() -> String>(f: F) -> String {
    f()
}
fn dbl(x: i32) -> i32 {
    x * 2
}
fn inc(x: i32) -> i32 {
    x + 1
}
fn main() {
    let add5 = make_adder(5);
    println!("{}", add5(1));
    println!("{}", apply(add5, 10));
    let mut c = make_counter();
    println!("{} {} {}", c(), c(), c());
    let mut c2 = make_counter();
    println!("{}", c2());
    let mut total = 0;
    let mut add = |x: i32| total += x;
    add(3);
    add(4);
    println!("{}", total);
    let s = String::from("moved");
    let f = move || s.len();
    println!("{} {}", f(), f());
    let t = String::from("once");
    println!("{}", call_once(move || t + "!"));
    let k = 10;
    println!("{}", apply_box(Box::new(move |x| x * k), 4));
    let mut fs: Vec<Box<dyn Fn(i32) -> i32>> = Vec::new();
    fs.push(Box::new(|x: i32| x + 1));
    fs.push(Box::new(|x: i32| x * x));
    println!("{:?}", fs.iter().map(|f| f(7)).collect::<Vec<_>>());
    let v = vec![1, 2, 3];
    let sum = |extra: i32| v.iter().sum::<i32>() + extra;
    println!("{}", sum(1));
    println!("{:?}", v);
    let mut x = 1;
    {
        let mut inc = || x += 1;
        inc();
        inc();
    }
    println!("{}", x);
    let compose = |f: fn(i32) -> i32, g: fn(i32) -> i32| move |x| g(f(x));
    println!("{}", compose(dbl, inc)(5));
}
