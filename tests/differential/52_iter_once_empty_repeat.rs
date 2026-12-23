// `std::iter::once`, `empty` and `repeat`.
use std::iter;

fn main() {
    let one: Vec<i32> = iter::once(7).collect();
    println!("{:?}", one);
    let none: Vec<String> = iter::empty().collect();
    println!("{:?} {}", none, iter::empty::<u8>().count());
    let threes: Vec<u32> = iter::repeat(3).take(4).collect();
    println!("{:?}", threes);
    let words: Vec<String> = iter::repeat(String::from("ab")).take(2).collect();
    println!("{:?}", words);
    let chained: Vec<i32> = iter::once(1).chain(iter::repeat(0).take(3)).chain(iter::once(9)).collect();
    println!("{:?}", chained);
    let mut o = iter::once('x');
    println!("{} {:?} {:?} {}", o.len(), o.next_back(), o.next(), o.len());
    let mut e = iter::empty::<i64>();
    println!("{} {:?} {:?}", e.len(), e.next(), e.next_back());
    let mut r = iter::repeat(5u8);
    println!("{:?} {:?} {:?}", r.next(), r.next_back(), r.nth(100));
    let total: i32 = iter::repeat(2).take(5).sum();
    println!("{}", total);
    let line: String = iter::repeat('-').take(6).collect();
    println!("{}", line);
    for x in iter::once(42).chain(iter::empty()) {
        println!("{}", x);
    }
}
