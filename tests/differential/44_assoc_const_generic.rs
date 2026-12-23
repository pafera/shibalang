trait Shape {
    const SIDES: u32;
    const NAME: &'static str;
    const SCALE: i64 = 10;
    fn sides(&self) -> u32 {
        Self::SIDES
    }
    fn scaled(&self, x: i64) -> i64 {
        x * Self::SCALE
    }
}
struct Tri;
struct Square;
impl Shape for Tri {
    const SIDES: u32 = 3;
    const NAME: &'static str = "triangle";
}
impl Shape for Square {
    const SIDES: u32 = 4;
    const NAME: &'static str = "square";
    const SCALE: i64 = 100;
}
impl Tri {
    fn doubled() -> i64 {
        Self::SCALE * 2
    }
}
fn describe<T: Shape>(shape: &T) -> String {
    format!("{} has {} sides, scale {}", T::NAME, shape.sides(), T::SCALE)
}
fn total<T>(n: u32) -> u32
where
    T: Shape,
{
    let mut sum = 0;
    for _ in 0..n {
        sum += T::SIDES;
    }
    sum
}
fn main() {
    println!("{}", describe(&Tri));
    println!("{}", describe(&Square));
    println!("{} {}", total::<Tri>(5), total::<Square>(5));
    println!("{} {}", Tri.scaled(7), Square.scaled(7));
    println!("{} {} {}", Tri::SCALE, Square::SCALE, Tri::doubled());
    println!("{}", Tri::NAME.len() + Square::NAME.len());
}
