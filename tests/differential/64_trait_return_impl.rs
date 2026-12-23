// `impl Trait` in a trait method's return type (RPITIT).
use std::fmt::Display;

trait Items {
    fn items(&self) -> impl Iterator<Item = u32>;
}

trait Refs {
    fn refs(&self) -> impl Iterator<Item = &u32>;
}

trait Show<X> {
    fn show(&self, x: X) -> impl Display;
}

struct Bag {
    v: Vec<u32>,
}

struct Count {
    n: u32,
}

struct Wrap<T> {
    inner: Vec<T>,
}

impl Items for Bag {
    fn items(&self) -> impl Iterator<Item = u32> {
        self.v.clone().into_iter().map(|x| x * 10)
    }
}

impl Items for Count {
    fn items(&self) -> std::ops::Range<u32> {
        0..self.n
    }
}

impl<T: Clone> Items for Wrap<T> {
    fn items(&self) -> impl Iterator<Item = u32> {
        std::iter::repeat(7).take(self.inner.len())
    }
}

impl Refs for Bag {
    fn refs(&self) -> impl Iterator<Item = &u32> {
        self.v.iter()
    }
}

impl Show<i32> for Bag {
    fn show(&self, x: i32) -> String {
        format!("{}/{}", x, self.v.len())
    }
}

impl Show<i32> for Count {
    fn show(&self, x: i32) -> impl Display {
        x + 5
    }
}

fn total<T: Items>(t: &T) -> u32 {
    let mut s = 0;
    for x in t.items() {
        s += x;
    }
    s
}

fn largest<T: Refs>(t: &T) -> u32 {
    let mut best = 0;
    for x in t.refs() {
        if *x > best {
            best = *x;
        }
    }
    best
}

fn shown<S: Show<i32>>(s: &S) -> String {
    format!("[{}]", s.show(7))
}

fn main() {
    let b = Bag { v: vec![3, 9, 4] };
    let c = Count { n: 5 };
    let w = Wrap { inner: vec![1u8, 2, 3] };
    println!("{} {} {}", total(&b), total(&c), total(&w));
    let r: std::ops::Range<u32> = c.items();
    println!("{} {}", r.start, r.end);
    let s: u32 = b.items().sum();
    println!("{}", s);
    println!("{}", Items::items(&b).count());
    println!("{}", largest(&b));
    println!("{} {}", shown(&b), shown(&c));
    println!("{}", c.show(1));
    let firsts: Vec<u32> = b.refs().map(|x| *x + 1).collect();
    println!("{:?}", firsts);
}
