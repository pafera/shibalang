// `_` parameters of functions and closures.
fn ignore(_: i32, _y: i32, _: &str) -> i32 {
    7
}

fn parse(s: &str) -> Result<i32, String> {
    let n = match s.parse::<i32>() {
        Ok(n) => n,
        Err(_) => return Err("bad".to_string()),
    };
    Ok(n)
}

fn dflt() -> i32 {
    9
}

fn main() {
    let r: Result<i32, String> = Err("x".to_string());
    let r2: Result<i32, i32> = r.map_err(|_| 5);
    println!("{:?}", r2);
    let v: Vec<i32> = vec![1, 2].iter().map(|_x| 0).collect();
    println!("{:?} {}", v, ignore(1, 2, "a"));
    let f = |_, b: i32| b;
    println!("{}", f(1, 2));
    let g = |_: i32, _: i32| 3;
    println!("{}", g(1, 2));
    let h = |_: String| 4;
    println!("{}", h(String::new()));
    let a = match "x".parse::<i32>() {
        Ok(v) => v,
        Err(_) => dflt(),
    };
    println!("{} {:?} {:?}", a, parse("x"), parse("3"));
    let n = vec!["a", "b", "c"].iter().filter(|_| true).count();
    println!("{}", n);
}
