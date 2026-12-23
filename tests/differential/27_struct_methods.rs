use std::ops::{Add, AddAssign, Index, IndexMut, Mul, Neg, Sub};
#[derive(Debug, Clone, Copy, PartialEq, Default)]
struct Vec2 {
    x: i32,
    y: i32,
}
impl Add for Vec2 {
    type Output = Vec2;
    fn add(self, o: Vec2) -> Vec2 {
        Vec2 { x: self.x + o.x, y: self.y + o.y }
    }
}
impl Sub for Vec2 {
    type Output = Vec2;
    fn sub(self, o: Vec2) -> Vec2 {
        Vec2 { x: self.x - o.x, y: self.y - o.y }
    }
}
impl Mul<i32> for Vec2 {
    type Output = Vec2;
    fn mul(self, k: i32) -> Vec2 {
        Vec2 { x: self.x * k, y: self.y * k }
    }
}
impl Neg for Vec2 {
    type Output = Vec2;
    fn neg(self) -> Vec2 {
        Vec2 { x: -self.x, y: -self.y }
    }
}
impl AddAssign for Vec2 {
    fn add_assign(&mut self, o: Vec2) {
        self.x += o.x;
        self.y += o.y;
    }
}
struct Grid {
    w: usize,
    cells: Vec<i32>,
}
impl Index<(usize, usize)> for Grid {
    type Output = i32;
    fn index(&self, rc: (usize, usize)) -> &i32 {
        &self.cells[rc.0 * self.w + rc.1]
    }
}
impl IndexMut<(usize, usize)> for Grid {
    fn index_mut(&mut self, rc: (usize, usize)) -> &mut i32 {
        &mut self.cells[rc.0 * self.w + rc.1]
    }
}
impl Vec2 {
    fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
    fn dot(&self, o: &Vec2) -> i32 {
        self.x * o.x + self.y * o.y
    }
    fn scale(&mut self, k: i32) -> &mut Self {
        self.x *= k;
        self.y *= k;
        self
    }
}
fn main() {
    let a = Vec2::new(1, 2);
    let b = Vec2 { x: 3, ..Default::default() };
    println!("{:?}", a + b * 2 - -a);
    let mut c = a;
    c += b;
    c.scale(2).scale(3);
    println!("{:?} {}", c, a.dot(&b));
    println!("{}", a == Vec2::new(1, 2));
    let mut g = Grid { w: 3, cells: vec![0; 6] };
    g[(1, 2)] = 5;
    g[(0, 0)] += 2;
    println!("{} {} {:?}", g[(1, 2)], g[(0, 0)], g.cells);
}
