// Bounds on associated types, checked at each impl and assumed in
// generic bodies.
use std::fmt::Debug;
use std::fmt::Display;

trait Source {
    type Item: Display + Clone;
    type Key: Debug + PartialOrd;
    fn get(&self) -> Self::Item;
    fn key(&self) -> Self::Key;
    fn twice(&self) -> String {
        let item = self.get();
        format!("{}{}", item.clone(), item)
    }
}

struct Num(i32);
struct Word(&'static str);

impl Source for Num {
    type Item = i32;
    type Key = u8;
    fn get(&self) -> i32 {
        self.0
    }
    fn key(&self) -> u8 {
        (self.0 % 7) as u8
    }
}

impl Source for Word {
    type Item = String;
    type Key = (usize, char);
    fn get(&self) -> String {
        self.0.to_string()
    }
    fn key(&self) -> (usize, char) {
        (self.0.len(), self.0.chars().next().unwrap_or(' '))
    }
}

fn show<S: Source>(s: &S) -> String {
    let item = s.get();
    format!("<{}> {:?} {}", item, s.key(), item.to_string().len())
}

fn larger<S: Source>(a: &S, b: &S) -> S::Item {
    if a.key() > b.key() {
        a.get()
    } else {
        b.get()
    }
}

fn main() {
    println!("{}", show(&Num(12)));
    println!("{}", show(&Word("hello")));
    println!("{}", Num(4).twice());
    println!("{}", Word("ab").twice());
    println!("{}", larger(&Num(6), &Num(8)));
    println!("{}", larger(&Word("zz"), &Word("abc")));
}
