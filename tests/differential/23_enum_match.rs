#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Color {
    Red,
    Green,
    Blue,
}
#[derive(Debug)]
enum Expr {
    Num(i64),
    Add(Box<Expr>, Box<Expr>),
    Mul(Box<Expr>, Box<Expr>),
    Neg(Box<Expr>),
}
fn eval(e: &Expr) -> i64 {
    match e {
        Expr::Num(n) => *n,
        Expr::Add(a, b) => eval(a) + eval(b),
        Expr::Mul(a, b) => eval(a) * eval(b),
        Expr::Neg(a) => -eval(a),
    }
}
fn classify(n: i32) -> &'static str {
    match n {
        i32::MIN..=-1 => "neg",
        0 => "zero",
        1 | 2 | 3 => "small",
        x if x % 2 == 0 => "even",
        _ => "odd",
    }
}
fn main() {
    println!("{:?}", Color::Red < Color::Blue);
    let e = Expr::Add(
        Box::new(Expr::Num(2)),
        Box::new(Expr::Mul(Box::new(Expr::Num(3)), Box::new(Expr::Neg(Box::new(Expr::Num(4)))))),
    );
    println!("{}", eval(&e));
    println!("{:?}", e);
    for n in [-5, 0, 2, 8, 9] {
        println!("{}", classify(n));
    }
    let t = (1, (2, 3));
    let (a, (b, c)) = t;
    println!("{}", a + b + c);
    let o = Some(5);
    match o.clone() {
        Some(n @ 1..=9) => println!("digit {}", n),
        Some(n) => println!("big {}", n),
        None => println!("none"),
    }
    if let Some(x) = o.clone().filter(|x| *x > 3) {
        println!("{}", x);
    }
    let Some(y) = o.clone() else { return };
    println!("{}", y);
    println!("{}", matches!(o, Some(v) if v > 4));
}
