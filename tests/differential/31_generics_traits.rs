use std::collections::BTreeMap;
use std::fmt::{Debug, Display};
trait Animal {
    fn name(&self) -> String;
    fn speak(&self) -> String {
        format!("{} makes a sound", self.name())
    }
}
struct Dog;
struct Cat(String);
impl Animal for Dog {
    fn name(&self) -> String {
        "dog".into()
    }
    fn speak(&self) -> String {
        "woof".into()
    }
}
impl Animal for Cat {
    fn name(&self) -> String {
        self.0.clone()
    }
}
struct Stack<T> {
    items: Vec<T>,
}
impl<T: Clone + Debug> Stack<T> {
    fn new() -> Self {
        Stack { items: Vec::new() }
    }
    fn push(&mut self, t: T) -> &mut Self {
        self.items.push(t);
        self
    }
    fn peek(&self) -> Option<&T> {
        self.items.last()
    }
}
fn show<T: Display>(items: &[T]) -> String {
    items.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",")
}
fn pair<A, B>(a: A, b: B) -> (B, A) {
    (b, a)
}
fn describe(a: &impl Animal) -> String {
    a.speak()
}
fn count<K: Ord + Clone, I: IntoIterator<Item = K>>(it: I) -> BTreeMap<K, usize> {
    let mut m = BTreeMap::new();
    for k in it {
        *m.entry(k).or_insert(0) += 1;
    }
    m
}
fn main() {
    println!("{} / {}", describe(&Dog), describe(&Cat("tom".into())));
    let mut s = Stack::new();
    s.push(1).push(2).push(3);
    println!("{:?} {:?}", s.peek(), s.items);
    println!("{}", show(&[1.5, 2.5]));
    println!("{}", show(&["a", "b"]));
    println!("{:?}", pair(1, "x"));
    println!("{:?}", count("mississippi".chars()));
    println!("{:?}", count(vec![3i32, 1, 3]));
    println!("{}", i32::default() + i32::from(3u8));
    let mut d: Vec<Box<dyn Animal>> = Vec::new();
    d.push(Box::new(Dog));
    d.push(Box::new(Cat("kit".into())));
    println!("{:?}", d.iter().map(|a| a.speak()).collect::<Vec<_>>());
    println!("{}", std::mem::size_of::<u64>() + std::mem::size_of::<(u8, u32)>());
}
