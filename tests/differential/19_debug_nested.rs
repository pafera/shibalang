#[derive(Debug, Clone, PartialEq)]
struct Point {
    x: i32,
    y: i32,
}
#[derive(Debug)]
struct Unit;
#[derive(Debug)]
struct Wrap(i32, String);
#[derive(Debug)]
enum Shape {
    Circle { center: Point, r: f64 },
    Rect(Point, Point),
    Empty,
}
#[derive(Debug)]
struct Scene {
    name: String,
    shapes: Vec<Shape>,
    tag: Option<Box<Wrap>>,
    pair: (u8, char),
    res: Result<i32, String>,
}
fn main() {
    let p = Point { x: 1, y: -2 };
    println!("{:?}", p);
    println!("{:#?}", p);
    println!("{:?}", Unit);
    println!("{:?}", Wrap(3, "w".to_string()));
    let mut shapes = Vec::new();
    shapes.push(Shape::Circle { center: p.clone(), r: 1.5 });
    shapes.push(Shape::Rect(Point { x: 0, y: 0 }, Point { x: 2, y: 3 }));
    shapes.push(Shape::Empty);
    let s = Scene {
        name: "s\"1".to_string(),
        shapes: shapes,
        tag: Some(Box::new(Wrap(9, "t".into()))),
        pair: (7, '\n'),
        res: Err("bad".to_string()),
    };
    println!("{:?}", s);
    println!("{:#?}", s);
    println!("{:?}", Some(Some(3)));
    let none: Option<i32> = None;
    println!("{:?}", none);
    println!("{:?}", vec![Some(1), None]);
    println!("{:?}", (1, "x"));
    println!("{:?}", [Ok::<i32, ()>(1), Err(())]);
    println!("{:?}", vec![vec![1], vec![]]);
    println!("{:?}", &&p);
    println!("{:?}", String::from("a\tb"));
    println!("{:?}", 1.0f64);
    println!("{:?}", 0.1f32);
    println!("{:?}", f64::NAN);
}
