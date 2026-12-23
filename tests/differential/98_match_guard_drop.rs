struct D {
    name: String,
}

impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.name);
    }
}

fn make(n: i32) -> (D, Option<i32>) {
    (D { name: format!("k{}", n) }, Some(n))
}

fn big(d: &D) -> bool {
    d.name.len() > 5
}

fn main() {
    match make(3) {
        (k, Some(n)) if n > 5 => println!("big {} {}", k.name, n),
        (k, _) => println!("other {}", k.name),
    }
    println!("after");
    let v = make(4);
    match v {
        (k, Some(n)) if n > 5 && big(&k) => println!("big {} {}", k.name, n),
        _ => println!("other2"),
    }
    println!("after2");
    let w = Some(D { name: String::from("w") });
    match w {
        Some(d) if d.name == "x" => println!("x {}", d.name),
        Some(d) if d.name == "w" => println!("w {}", d.name),
        _ => println!("none"),
    }
    println!("after3");
    for i in 0..3 {
        match make(i) {
            (k, Some(n)) if n % 2 == 0 => println!("even {}", k.name),
            (_, _) => println!("odd"),
        }
    }
    let y = Some(D { name: String::from("y") });
    match y {
        Some(d) if (|| d.name.len() > 5)() => println!("long {}", d.name),
        Some(d) => println!("short {}", d.name),
        None => println!("none"),
    }
    let z = (D { name: String::from("z1") }, Some(D { name: String::from("z2") }));
    match z {
        (a, Some(b)) if a.name == "z1" && b.name.len() == 2 => println!("both {} {}", a.name, b.name),
        _ => println!("neither"),
    }
    println!("end");
}
