// `vec![Box::new(..)]` as `Vec<Box<dyn T>>`: each element coerces to
// the expected element type, and the elements move in (no `Clone`).
trait Shape {
    fn area(&self) -> i64;
    fn name(&self) -> String;
}

struct Square(i64);
struct Circle(i64);

impl Shape for Square {
    fn area(&self) -> i64 {
        self.0 * self.0
    }
    fn name(&self) -> String {
        "square".to_string()
    }
}

impl Shape for Circle {
    fn area(&self) -> i64 {
        3 * self.0 * self.0
    }
    fn name(&self) -> String {
        "circle".to_string()
    }
}

struct Scene {
    shapes: Vec<Box<dyn Shape>>,
    hooks: Vec<Box<dyn Fn(i32) -> i32>>,
}

fn shapes() -> Vec<Box<dyn Shape>> {
    vec![Box::new(Square(2)), Box::new(Circle(1))]
}

fn main() {
    let scene = Scene {
        shapes: vec![Box::new(Circle(2)), Box::new(Square(5))],
        hooks: vec![Box::new(|x| x + 1), Box::new(move |x| x * 3)],
    };
    let more = shapes();
    for s in scene.shapes.iter().chain(more.iter()) {
        println!("{} {}", s.name(), s.area());
    }
    for h in &scene.hooks {
        println!("{}", h(5));
    }
    let calls: Vec<Box<dyn Fn()>> = vec![Box::new(|| println!("one")), Box::new(|| println!("two"))];
    for c in calls.iter() {
        c();
    }
    let owned = vec![String::from("a"), String::from("b")];
    println!("{:?} {}", owned, shapes().len());
}
