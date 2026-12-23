use std::collections::{BinaryHeap, VecDeque};
fn main() {
    let mut d: VecDeque<i32> = VecDeque::new();
    d.push_back(1);
    d.push_back(2);
    d.push_front(0);
    println!("{:?} {:?} {:?}", d, d.front(), d.back());
    println!("{:?}", d.pop_front());
    d.push_back(5);
    d.push_back(6);
    println!("{:?} {}", d.iter().collect::<Vec<_>>(), d.len());
    println!("{}", d[1]);
    let mut h = BinaryHeap::new();
    for x in [5, 1, 8, 3] {
        h.push(x);
    }
    println!("{:?}", h.peek());
    let mut out = vec![];
    while let Some(x) = h.pop() {
        out.push(x);
    }
    println!("{:?}", out);
    let mut v = vec![0; 3];
    v.resize(5, 9);
    println!("{:?}", v);
    let v2: Vec<(usize, char)> = "abc".chars().enumerate().collect();
    println!("{:?}", v2);
    let (a, b): (Vec<i32>, Vec<char>) = vec![(1, 'a'), (2, 'b')].into_iter().unzip();
    println!("{:?} {:?}", a, b);
    let mut vv = vec![3, 1, 2];
    vv.swap_remove(0);
    println!("{:?}", vv);
    let sp = vv.split_off(1);
    println!("{:?} {:?}", vv, sp);
    let mut x = vec![1, 2, 3, 4];
    println!("{:?}", x);
    println!("{:?}", x.chunks_exact(2).collect::<Vec<_>>());
    println!("{:?}", x.first().copied().unwrap_or(0));
    println!("{}", vec![1u8; 4].capacity() >= 4);
    println!("{:?}", [3, 4].iter().map(|x| x * 2).rev().collect::<VecDeque<_>>());
    println!("{:?}", vec![1, 2, 3].iter().rev().skip(1).collect::<Vec<_>>());
}
