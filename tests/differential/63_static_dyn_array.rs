// A static array of `&'static dyn Trait`.
use std::fmt::Display;

trait Shape: Sync {
    fn area(&self) -> u32;
    fn name(&self) -> String {
        String::from("shape")
    }
    // Generic, so not in the vtable: callable on a concrete type only.
    fn scaled<T: Into<u32>>(&self, by: T) -> u32
    where
        Self: Sized,
    {
        self.area() * by.into()
    }
}

struct Circle;

struct Square {
    side: u32,
}

struct Rect(u32, u32);

enum Tile {
    Small,
    Big(u32),
}

impl Shape for Circle {
    fn area(&self) -> u32 {
        3
    }
}

impl Shape for Square {
    fn area(&self) -> u32 {
        self.side * self.side
    }
    fn name(&self) -> String {
        format!("square {}", self.side)
    }
}

impl Shape for Rect {
    fn area(&self) -> u32 {
        self.0 * self.1
    }
}

impl Shape for Tile {
    fn area(&self) -> u32 {
        match self {
            Tile::Small => 1,
            Tile::Big(n) => *n,
        }
    }
    fn name(&self) -> String {
        String::from("tile")
    }
}

const SQUARE: Square = Square { side: 5 };

static ALL: [&dyn Shape; 6] = [
    &Circle,
    &Square { side: 2 },
    &Rect(2, 3),
    &Tile::Small,
    &Tile::Big(7),
    &SQUARE,
];

static FIRST: &dyn Shape = &Rect(4, 4);

const BOTH: [&(dyn Shape + Sync); 2] = [&Circle, &Square { side: 3 }];

static LABELS: [&(dyn Display + Sync); 3] = [&1u8, &"two", &'3'];

struct Named {
    tag: &'static str,
    shape: &'static dyn Shape,
}

static NAMED: [Named; 2] = [
    Named { tag: "a", shape: &Circle },
    Named { tag: "b", shape: &Tile::Big(9) },
];

fn total(shapes: &[&dyn Shape]) -> u32 {
    shapes.iter().map(|s| s.area()).sum()
}

fn main() {
    for s in ALL.iter() {
        println!("{} {}", s.name(), s.area());
    }
    println!("total {}", total(&ALL));
    println!("first {}", FIRST.area());
    for s in BOTH {
        println!("both {} {}", s.name(), s.area());
    }
    let mut i = 0;
    while i < LABELS.len() {
        println!("label {}", LABELS[i]);
        i += 1;
    }
    for n in NAMED.iter() {
        println!("{} {}", n.tag, n.shape.area());
    }
    println!("scaled {}", Circle.scaled(4u8));
}
