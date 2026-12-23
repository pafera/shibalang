struct D {
    name: String,
}

impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.name);
    }
}

enum E {
    A(i32),
    B(i32),
    C(i32, i32),
    N,
}

#[derive(Debug)]
enum Shape {
    Circle { r: i64 },
    Square { side: i64 },
    Rect { w: i64, h: i64 },
}

// What rustc accepts in a guard.
#[derive(Clone, Copy)]
enum K {
    A,
    B(i32),
}

struct P {
    kind: K,
    pos: usize,
    v: Vec<i32>,
}

impl P {
    fn step(&mut self, other: &mut Vec<i32>) -> i32 {
        match self.kind {
            K::A if push(other) => 1,
            K::B(n) if {
                self.pos += n as usize;
                self.v.push(n);
                n > 0
            } =>
            {
                n
            }
            _ => 0,
        }
    }
}

fn push(v: &mut Vec<i32>) -> bool {
    v.push(1);
    v.len() > 1
}

fn val(r: Result<i64, i64>) -> i64 {
    match r {
        Ok(n) | Err(n) => n,
    }
}

fn either(t: (Option<String>, Option<String>)) -> String {
    match t {
        (Some(d), _) | (_, Some(d)) => d,
        _ => String::from("none"),
    }
}

fn pick(t: (Option<i32>, Option<i32>)) -> i32 {
    match t {
        (Some(n), _) | (_, Some(n)) if n > 5 => n,
        (Some(n), _) | (_, Some(n)) if n < 0 => -n,
        _ => 0,
    }
}

fn nested(o: Option<Result<i32, i32>>) -> i32 {
    match o {
        Some(Ok(x) | Err(x)) => x,
        None => -1,
    }
}

fn two(e: (E, E)) -> i32 {
    match e {
        (E::A(x) | E::B(x), E::A(y) | E::B(y)) => x * 10 + y,
        (E::C(x, y) | E::C(y, x), _) if x > y => x - y,
        _ => 0,
    }
}

fn small(n: Option<i32>) -> &'static str {
    match n {
        Some(1 | 2) => "one or two",
        Some(_) => "other",
        None => "none",
    }
}

fn area(s: &Shape) -> i64 {
    match s {
        Shape::Circle { r: side } | Shape::Square { side } => side * side,
        Shape::Rect { w, h } => w * h,
    }
}

fn at_binding(v: Option<i32>) -> i32 {
    match v {
        Some(n @ (1 | 5)) | Some(n @ 10) => n * 100,
        Some(n) => n,
        None => 0,
    }
}

fn main() {
    println!("{}", val(Ok(3)));
    println!("{}", val(Err(5)));
    println!("{}", either((None, Some(String::from("right")))));
    println!("{}", either((Some(String::from("left")), Some(String::from("x")))));
    println!("{}", either((None, None)));
    println!("{}", pick((Some(1), Some(9))));
    println!("{}", pick((Some(7), Some(9))));
    println!("{}", pick((Some(1), Some(-4))));
    println!("{}", pick((Some(-2), Some(3))));
    println!("{}", pick((None, None)));
    println!("{}", nested(Some(Ok(4))));
    println!("{}", nested(Some(Err(6))));
    println!("{}", nested(None));
    println!("{}", two((E::B(1), E::A(2))));
    println!("{}", two((E::A(3), E::B(4))));
    println!("{}", two((E::C(2, 9), E::N)));
    println!("{}", two((E::C(9, 2), E::N)));
    println!("{}", two((E::N, E::N)));
    println!("{} {} {}", small(Some(2)), small(Some(3)), small(None));
    println!("{}", area(&Shape::Circle { r: 3 }));
    println!("{}", area(&Shape::Square { side: 4 }));
    println!("{}", area(&Shape::Rect { w: 2, h: 5 }));
    println!("{:?}", Shape::Rect { w: 1, h: 1 });
    println!("{} {} {}", at_binding(Some(5)), at_binding(Some(10)), at_binding(Some(7)));

    // if let, while let, let-else, matches!, let, closure
    let r: Result<i64, i64> = Err(8);
    if let Some(Ok(n) | Err(n)) = Some(r) {
        println!("if let {}", n);
    }
    let mut stack: Vec<Result<i32, i32>> = vec![Ok(1), Err(2), Ok(3)];
    while let Some(Ok(v) | Err(v)) = stack.pop() {
        println!("while let {}", v);
    }
    let t = (None, Some(4));
    let ((Some(k), _) | (_, Some(k))) = t else {
        return;
    };
    println!("let else {}", k);
    println!("{}", matches!(t, (Some(n), _) | (_, Some(n)) if n == 4));
    let (Ok(z) | Err(z)) = r;
    println!("let {}", z);
    let f = |(Ok(q) | Err(q)): Result<i32, i32>| q + 1;
    println!("closure {} {}", f(Ok(1)), f(Err(10)));

    // Drop payloads: exactly one drop, the scrutinee is moved.
    let pair = (None, Some(D { name: String::from("b") }));
    match pair {
        (Some(d), _) | (_, Some(d)) => println!("got {}", d.name),
        _ => println!("none"),
    }
    println!("after move");
    let pair2 = (Some(D { name: String::from("c") }), Some(D { name: String::from("e") }));
    match pair2 {
        (Some(d), _) | (_, Some(d)) if d.name == "e" => println!("guarded {}", d.name),
        _ => println!("fell through"),
    }
    println!("after guard");
    let res: Result<D, D> = Err(D { name: String::from("err") });
    let (Ok(d) | Err(d)) = res;
    println!("bound {}", d.name);

    // ref and ref mut through an or-pattern
    let mut rr: Result<String, String> = Err(String::from("ref"));
    match rr {
        Ok(ref mut s) | Err(ref mut s) => s.push('!'),
    }
    match &rr {
        Ok(s) | Err(s) => println!("{}", s),
    }
    match rr {
        Ok(ref s) | Err(ref s) => println!("{}", s.len()),
    }
    let mut v2: (Option<i32>, Option<i32>) = (None, Some(1));
    if let (Some(x), _) | (_, Some(x)) = &mut v2 {
        *x += 10;
    }
    println!("{:?}", v2);
    // order swapped
    let swap = match (1, 2) {
        (x, 1) | (1, x) => x,
        _ => 0,
    };
    println!("swap {}", swap);
    for i in 0..4 {
        match (i % 2 == 0, i) {
            (true, n) | (false, n) if n > 1 => println!("loop {}", n),
            _ => continue,
        }
    }

    let mut p = P { kind: K::B(2), pos: 0, v: vec![] };
    let mut other = vec![0];
    println!("step {} {} {:?}", p.step(&mut other), p.pos, p.v);
    p.kind = K::A;
    println!("step {} {:?}", p.step(&mut other), other);
    let o = Some(5);
    for i in 0..3 {
        match o {
            Some(n) if {
                other.push(n);
                let f = || n + i;
                f() > 6
            } =>
            {
                println!("big {}", n)
            }
            Some(_) if i == 0 => continue,
            Some(_) if i == 2 => break,
            _ => println!("other"),
        }
    }
    println!("{}", other.len());
    let mut pr = (Some(1), 2);
    match pr.0 {
        Some(n) if {
            pr.1 += n;
            true
        } =>
        {
            println!("{}", pr.1)
        }
        _ => {}
    }
    let mut v = Some(vec![1]);
    match v {
        Some(ref mut x) if x.len() > 0 => {
            x.push(2);
            println!("{:?}", x)
        }
        _ => {}
    }
    match v {
        Some(ref x) if x.len() > 1 => println!("{:?}", x),
        _ => {}
    }
    // A guard may write below what its arm tested (a shallow fake borrow).
    let mut s = [1, 2, 3];
    println!("{}", set_first(&mut s));
    for (Ok(x) | Err(x)) in [Ok(1), Err(2)] {
        println!("for {}", x);
    }
    let [(..), (m, _)] = [(1, 2), (3, 4)];
    println!("{}", m);
}

fn set_first(s: &mut [i32]) -> i32 {
    match *s {
        [_, _, ..] if {
            s[0] = 9;
            true
        } =>
        {
            s[0]
        }
        _ => 0,
    }
}
