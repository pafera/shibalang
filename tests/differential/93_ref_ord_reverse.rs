use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

fn main() {
    let words = ["pear", "apple", "fig"];
    let mut refs: Vec<&&str> = words.iter().collect();
    refs.sort();
    println!("{:?}", refs);
    let nums = [3, 1, 2];
    let mut nrefs: Vec<&i32> = nums.iter().collect();
    nrefs.sort();
    println!("{:?}", nrefs);
    let strs = vec!["b", "c", "a"];
    println!("{:?} {:?}", strs.iter().max(), strs.iter().min());
    let mut heap = BinaryHeap::new();
    heap.push(Reverse((5u64, 1u32)));
    heap.push(Reverse((2, 9)));
    heap.push(Reverse((2, 3)));
    while let Some(Reverse((t, id))) = heap.pop() {
        println!("{} {}", t, id);
    }
    println!("{}", Reverse(1) < Reverse(2));
    println!("{:?}", Reverse(7));
    let mut v = vec![3, 1, 2];
    v.sort_by_key(|x| Reverse(*x));
    println!("{:?}", v);
    let c = RefCell::new(5);
    println!("{} {:?}", c.borrow(), c.borrow());
    *c.borrow_mut() += 1;
    println!("{}", c.borrow_mut());
    println!("{:?}", c.borrow_mut());
    let s = RefCell::new(vec![1, 2]);
    println!("{:?}", s.borrow());
    println!("{:?}", s.borrow_mut());
}
