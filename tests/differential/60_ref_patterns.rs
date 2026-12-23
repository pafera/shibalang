// `ref` and `ref mut` bindings borrow the matched place.
struct Theme {
    glob: Option<String>,
    count: Option<u32>,
}

impl Theme {
    fn describe(&self) -> usize {
        match self.glob {
            Some(ref g) => g.len(),
            None => 0,
        }
    }

    fn bump(&mut self) {
        if let Some(ref mut n) = self.count {
            *n += 1;
        }
    }
}

fn main() {
    let mut theme = Theme {
        glob: Some(String::from("*.rs")),
        count: Some(1),
    };
    println!("{}", theme.describe());
    theme.bump();
    theme.bump();
    println!("{:?} {:?}", theme.glob, theme.count);

    let mut total = 10;
    match total {
        ref mut t => *t += 5,
    }
    println!("{}", total);

    let opt: Option<String> = Some(String::from("hello"));
    match opt {
        ref whole @ Some(_) => println!("matched {:?}", whole),
        None => println!("none"),
    }
    println!("still {:?}", opt);

    let t = (String::from("kept"), String::from("moved"));
    let (ref a, b) = t;
    println!("{} {}", a, b);
    println!("{}", t.0);

    let names = vec![String::from("x"), String::from("y")];
    for name in &names {
        match *name {
            ref s if s.len() == 1 => println!("short {}", s),
            _ => println!("long"),
        }
    }
    let pair = Some((String::from("p"), 3));
    if let Some((ref s, n)) = pair {
        println!("{} {}", s, n);
    }
    println!("{:?}", pair);
}
