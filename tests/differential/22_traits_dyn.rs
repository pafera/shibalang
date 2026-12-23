use std::fmt;
trait Shape {
    fn area(&self) -> f64;
    fn name(&self) -> String {
        "shape".to_string()
    }
}
struct Sq(f64);
struct Circ(f64);
impl Shape for Sq {
    fn area(&self) -> f64 {
        self.0 * self.0
    }
    fn name(&self) -> String {
        "sq".to_string()
    }
}
impl Shape for Circ {
    fn area(&self) -> f64 {
        3.0 * self.0 * self.0
    }
}
impl fmt::Display for Sq {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "Sq({:?})", self.0)
    }
}
fn total(v: &[Box<dyn Shape>]) -> f64 {
    v.iter().map(|s| s.area()).sum()
}
fn largest<T: PartialOrd + Copy>(v: &[T]) -> T {
    let mut m = v[0];
    for &x in v {
        if x > m {
            m = x;
        }
    }
    m
}
fn main() {
    let mut v: Vec<Box<dyn Shape>> = Vec::new();
    v.push(Box::new(Sq(2.0)));
    v.push(Box::new(Circ(1.0)));
    println!("{:?}", total(&v));
    for s in &v {
        println!("{} {:?}", s.name(), s.area());
    }
    println!("{}", Sq(1.5));
    println!("{:>10}|", Sq(1.5).to_string());
    println!("{}", largest(&[3, 9, 2]));
    println!("{:?}", largest(&[1.5, 0.5]));
    println!("{}", largest(&['a', 'z', 'c']));
}
