// `count`, `last`, `fold` and `for_each` take `self` by value, so a
// field of a by-value `self` can be consumed.
struct S<I> {
    it: I,
}

impl<I: Iterator<Item = i32>> S<I> {
    fn n(self) -> usize {
        self.it.count()
    }
    fn end(self) -> Option<i32> {
        self.it.last()
    }
    fn total(self) -> i32 {
        self.it.fold(0, |a, b| a + b)
    }
    fn show(self) {
        self.it.for_each(|x| print!("{} ", x));
        println!("");
    }
}

fn count_mut<I: Iterator>(it: &mut I) -> usize {
    it.count()
}

fn main() {
    println!("{}", S { it: vec![1, 2, 3].into_iter() }.n());
    println!("{:?}", S { it: vec![1, 2, 3].into_iter() }.end());
    println!("{}", S { it: vec![1, 2, 3].into_iter() }.total());
    S { it: vec![4, 5].into_iter() }.show();
    let v = vec![3, 1, 2];
    println!("{:?} {:?} {}", v.iter().max(), v.iter().last(), v.iter().count());
    let mut it = v.iter();
    it.next();
    println!("{}", count_mut(&mut it));
    let mut chars = "hello".chars();
    chars.next();
    let rc = &mut chars;
    println!("{:?}", rc.last());
    let mut it2 = vec![1, 2, 3].into_iter();
    let r: &mut dyn Iterator<Item = i32> = &mut it2;
    r.next();
    println!("{}", r.count());
    let mut words = "a b c".split(' ');
    let firsts: Vec<&str> = (&mut words).take(2).collect();
    println!("{:?} {:?}", firsts, words.next());
    let b: Box<dyn Iterator<Item = i32>> = Box::new(vec![4, 5].into_iter());
    println!("{}", b.fold(1, |a, x| a * x));
}
