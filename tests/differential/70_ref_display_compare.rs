// `&T: Display`/`Debug` when `T` is, and `&A < &B` whenever `A: PartialOrd<B>`.
use std::fmt::{Debug, Display};

fn show<T: Display>(x: T) -> String {
    format!("[{}]", x)
}

fn dbg<T: Debug>(x: T) -> String {
    format!("[{:?}]", x)
}

fn largest<T: PartialOrd>(items: &[T]) -> Option<&T> {
    let mut best: Option<&T> = None;
    for item in items {
        if best.is_none() || Some(item) > best {
            best = Some(item);
        }
    }
    best
}

fn main() {
    let s = String::from("hi");
    println!("{}", show(&s));
    println!("{}", show(&&5));
    println!("{}", show(&"str"));
    println!("{}", dbg(&vec![1, 2]));
    println!("{}", dbg(&&'c'));
    println!("{}", Some(&1.5) < Some(&2.0));
    println!("{}", Some(&"a") < Some(&"b"));
    println!("{}", Some(&"a") == Some(&"a"));
    println!("{}", &2.5 >= &2.5);
    println!("{}", &&3 > &&4);
    println!("{}", &s < &String::from("ho"));
    println!("{}", "abc" < "abd");
    println!("{:?}", largest(&[1.5, 3.25, 2.0]));
    println!("{:?}", largest(&["pear", "apple", "zoo"]));
    let words = vec!["b", "a", "c"];
    println!("{:?}", words.iter().max() > Some(&"b"));
    println!("{:?}", [0.5, f64::NAN].iter().next() < Some(&1.0));
    let b: &dyn Display = &6;
    println!("{} {} {}", b, b.to_string(), show(b));
    let labels: Vec<&dyn Display> = vec![&1u8, &"x", &'c'];
    for l in labels.iter() {
        println!("{} {}", l, show(l));
    }
    let debugs: Vec<&dyn Debug> = vec![&1u8, &"x"];
    println!("{:?}", debugs);
}
