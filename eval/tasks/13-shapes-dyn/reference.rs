use std::io::BufRead;

const PI: f64 = 3.141592653589793;

trait Shape {
    fn name(&self) -> &str;
    fn area(&self) -> f64;
    fn perimeter(&self) -> f64;
}

struct Circle {
    r: f64,
}

struct Rect {
    w: f64,
    h: f64,
}

struct Triangle {
    a: f64,
    b: f64,
    c: f64,
}

impl Shape for Circle {
    fn name(&self) -> &str {
        "circle"
    }
    fn area(&self) -> f64 {
        PI * self.r * self.r
    }
    fn perimeter(&self) -> f64 {
        2.0 * PI * self.r
    }
}

impl Shape for Rect {
    fn name(&self) -> &str {
        "rect"
    }
    fn area(&self) -> f64 {
        self.w * self.h
    }
    fn perimeter(&self) -> f64 {
        2.0 * (self.w + self.h)
    }
}

impl Shape for Triangle {
    fn name(&self) -> &str {
        "triangle"
    }
    fn area(&self) -> f64 {
        let s = self.perimeter() / 2.0;
        (s * (s - self.a) * (s - self.b) * (s - self.c)).sqrt()
    }
    fn perimeter(&self) -> f64 {
        self.a + self.b + self.c
    }
}

fn parse(line: &str) -> Option<Box<dyn Shape>> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let nums: Vec<f64> = words.iter().skip(1).filter_map(|w| w.parse().ok()).collect();
    if nums.len() + 1 != words.len() {
        return None;
    }
    match (words.first().copied(), nums.as_slice()) {
        (Some("circle"), &[r]) => Some(Box::new(Circle { r })),
        (Some("rect"), &[w, h]) => Some(Box::new(Rect { w, h })),
        (Some("triangle"), &[a, b, c]) => Some(Box::new(Triangle { a, b, c })),
        _ => None,
    }
}

fn main() {
    let mut shapes: Vec<Box<dyn Shape>> = Vec::new();
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        match parse(&line) {
            Some(s) => {
                println!("{} area={:.2} perimeter={:.2}", s.name(), s.area(), s.perimeter());
                shapes.push(s);
            }
            None => println!("skipped: {line}"),
        }
    }
    let total: f64 = shapes.iter().map(|s| s.area()).sum();
    println!("total area={total:.2}");
    let mut largest: Option<&Box<dyn Shape>> = None;
    for s in &shapes {
        if largest.is_none_or(|l| s.area() > l.area()) {
            largest = Some(s);
        }
    }
    println!("largest: {}", largest.map_or("none", |s| s.name()));
    let mut order: Vec<&Box<dyn Shape>> = shapes.iter().collect();
    order.sort_by(|a, b| b.area().partial_cmp(&a.area()).unwrap());
    let names: Vec<&str> = order.iter().map(|s| s.name()).collect();
    println!("by area: {}", names.join(" "));
}
