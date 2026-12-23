// `VecDeque::drain` over any range, on a wrapped ring, double-ended;
// what is not taken drops front to back with the iterator.
use std::collections::VecDeque;
use std::ops::Bound;

struct D(u32);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn ring() -> VecDeque<i32> {
    let mut q: VecDeque<i32> = VecDeque::new();
    for i in 0..6 {
        q.push_back(i);
    }
    q.push_front(-1);
    q.push_front(-2);
    q.pop_front();
    q.push_back(6);
    q
}

fn main() {
    let mut q = ring();
    println!("{:?}", q);
    let d: Vec<i32> = q.drain(1..3).collect();
    println!("{:?} {:?}", d, q);
    let d: Vec<i32> = q.drain(..=1).collect();
    println!("{:?} {:?}", d, q);
    let d: Vec<i32> = q.drain(2..).rev().collect();
    println!("{:?} {:?}", d, q);
    let d: Vec<i32> = q.drain(..).collect();
    println!("{:?} {:?} {}", d, q, q.len());
    q.push_back(9);
    q.push_front(8);
    println!("{:?}", q);
    let mut q = ring();
    let d: Vec<i32> = q.drain((Bound::Excluded(2), Bound::Unbounded)).collect();
    println!("{:?} {:?}", d, q);
    let mut q = ring();
    let mut it = q.drain(2..6);
    println!("{:?} {:?} {:?} {}", it.next(), it.next_back(), it.next(), it.len());
    drop(it);
    println!("{:?}", q);
    q.push_back(100);
    q.push_front(200);
    println!("{:?} {}", q, q.len());
    let mut q = ring();
    println!("{}", q.drain(3..3).count());
    println!("{}", q.drain(8..).count());
    println!("{:?}", q);

    let mut e: VecDeque<D> = VecDeque::new();
    for i in 1..=6 {
        e.push_back(D(i));
    }
    {
        let mut it = e.drain(1..5);
        let a = it.next();
        let b = it.next_back();
        println!("took");
        drop(it);
        println!("dropped it");
    }
    println!("rest {}", e.len());
    let mut f: VecDeque<D> = VecDeque::new();
    for i in 1..=4 {
        f.push_front(D(i));
    }
    drop(f.drain(..2));
    println!("front drained");
    drop(f);
    println!("end");
}
