// Qualified paths `<T as Trait>::f`, `<T as Trait>::C` and
// `<T as Trait>::Name` in types, where-clauses and turbofish.
trait Tr {
    const C: i32;
    fn m(x: i32) -> i32;
}

struct S;

impl Tr for S {
    const C: i32 = 3;
    fn m(x: i32) -> i32 {
        x + 1
    }
}

trait Bag<A> {
    fn put(&mut self, a: A);
    fn put_two(&mut self, a: A, b: A) {
        <Self as Bag<A>>::put(self, a);
        <Self as Bag<A>>::put(self, b);
    }
}

struct V {
    items: Vec<i32>,
}

impl Bag<i32> for V {
    fn put(&mut self, a: i32) {
        self.items.push(a);
    }
}

trait Shape {
    type Unit;
    const SIDES: u32;
    fn unit(&self) -> <Self as Shape>::Unit;
    fn describe(&self) -> u32 {
        <Self as Shape>::SIDES * 10
    }
}

struct Sq;

impl Shape for Sq {
    type Unit = f64;
    const SIDES: u32 = 4;
    fn unit(&self) -> <Self as Shape>::Unit {
        1.5
    }
}

fn first<I: Iterator>(mut it: I) -> Option<<I as Iterator>::Item> {
    it.next()
}

fn g<T: Tr>() -> i32 {
    <T as Tr>::m(1) + <T as Tr>::C
}

fn sum_all<I>(it: I) -> <I as Iterator>::Item
where
    I: Iterator,
    <I as Iterator>::Item: std::ops::Add<Output = <I as Iterator>::Item> + Default,
{
    let mut t = <<I as Iterator>::Item as Default>::default();
    for x in it {
        t = t + x;
    }
    t
}

fn main() {
    println!("{}", <S as Tr>::m(4));
    println!("{}", <S as Tr>::C);
    println!("{}", g::<S>());
    println!("{:?}", first(vec![1, 2].into_iter()));
    let mut w: Vec<i32> = Vec::new();
    <Vec<i32> as Extend<i32>>::extend(&mut w, vec![5]);
    println!("{:?}", w);
    println!("{}", <i32 as Default>::default());
    println!("{}", <str>::len("abc"));
    let v: Vec<String> = vec![1, 2].iter().map(<i32 as ToString>::to_string).collect();
    println!("{:?}", v);
    let x: <Vec<u8> as IntoIterator>::Item = 7;
    println!("{}", x);
    println!("{}", sum_all(vec![1, 2, 3].into_iter()));
    println!("{:?}", <Vec<i32>>::new());
    let mut b = V { items: Vec::new() };
    b.put_two(1, 2);
    <V as Bag<i32>>::put(&mut b, 3);
    println!("{:?}", b.items);
    println!("{} {}", Sq.unit(), Sq.describe());
    let n: Option<<Sq as Shape>::Unit> = Some(2.0);
    println!("{:?}", n);
}
