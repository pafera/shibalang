// `Copy` is `Clone`'s subtrait, so a `T: Copy` value can be cloned.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Point {
    x: i32,
    y: i32,
}

#[derive(Debug, Copy)]
struct Manual(u8);

impl Clone for Manual {
    fn clone(&self) -> Manual {
        *self
    }
}

fn dup<T: Copy>(x: &T) -> (T, T) {
    (x.clone(), *x)
}

fn all<T>(v: &[T]) -> Vec<T>
where
    T: Copy,
{
    v.iter().map(|x| x.clone()).collect()
}

fn main() {
    println!("{:?}", dup(&3));
    println!("{:?}", dup(&Point { x: 1, y: 2 }));
    println!("{:?}", dup(&Manual(7)));
    println!("{:?}", all(&[1.5, 2.5]));
    let p = Point { x: 3, y: 4 };
    let q = p;
    println!("{}", p == q.clone());
}
