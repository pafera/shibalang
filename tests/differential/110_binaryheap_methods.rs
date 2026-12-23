// `BinaryHeap` `into_vec`, `peek_mut`, `drain`, `retain`, `append`,
// `clear`, `with_capacity`, `from([..])`, `Clone`, `Debug`, `Default`; the
// heap's own order (`into_vec`, `{:?}`, `iter`) is Rust's after each.
use std::collections::BinaryHeap;

struct D(u32);
impl PartialEq for D {
    fn eq(&self, other: &D) -> bool {
        self.0 == other.0
    }
}
impl Eq for D {}
impl PartialOrd for D {
    fn partial_cmp(&self, other: &D) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for D {
    fn cmp(&self, other: &D) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn main() {
    let mut h: BinaryHeap<i32> = BinaryHeap::from(vec![5, 1, 8, 3, 9, 2, 7]);
    println!("{:?} {}", h, h.len());
    println!("{:?}", h.clone().into_vec());
    println!("{:?}", h.clone().into_sorted_vec());
    println!("{:?}", h.iter().collect::<Vec<_>>());
    let from_array = BinaryHeap::from([4, 6, 2, 9, 1]);
    println!("{:?}", from_array.into_vec());
    let v: Vec<i32> = Vec::from(h.clone());
    println!("{:?}", v);

    if let Some(mut top) = h.peek_mut() {
        *top = 0;
    }
    println!("{:?} {:?}", h.peek(), h);
    if let Some(top) = h.peek_mut() {
        println!("top {}", *top);
    }
    println!("{:?}", h);
    if let Some(mut top) = h.peek_mut() {
        *top += 20;
    }
    println!("{:?} {}", h, h.len());
    let mut empty: BinaryHeap<i32> = BinaryHeap::new();
    println!("{}", empty.peek_mut().is_none());

    let mut r: BinaryHeap<i32> = (1..=20).collect();
    r.retain(|x| x % 3 != 0);
    println!("{:?}", r.clone().into_vec());
    let mut r2: BinaryHeap<i32> = (1..=20).collect();
    r2.retain(|x| *x > 17 || *x < 3);
    println!("{:?}", r2.into_vec());
    let mut r3: BinaryHeap<i32> = (1..=40).collect();
    r3.retain(|x| *x != 20);
    println!("{:?}", r3.into_vec());
    let mut r4: BinaryHeap<i32> = (1..=10).collect();
    r4.retain(|_| true);
    println!("{:?}", r4.into_vec());

    let mut a: BinaryHeap<i32> = (1..=6).collect();
    let mut b: BinaryHeap<i32> = vec![10, 0, 7].into();
    a.append(&mut b);
    println!("{:?} {} {:?}", a.clone().into_vec(), b.len(), b);
    let mut big: BinaryHeap<i32> = (1..=50).collect();
    let mut small: BinaryHeap<i32> = vec![100, 60].into();
    big.append(&mut small);
    println!("{:?}", big.into_vec());
    let mut a2: BinaryHeap<i32> = (1..=40).collect();
    let mut b2: BinaryHeap<i32> = vec![100, 60, 3].into();
    a2.append(&mut b2);
    println!("{:?}", a2.into_vec());

    let drained: Vec<i32> = a.drain().collect();
    println!("{:?} {}", drained, a.len());
    let mut c: BinaryHeap<i32> = BinaryHeap::with_capacity(10);
    c.push(2);
    c.push(7);
    println!("{} {:?}", c.capacity() >= 10, c);
    c.clear();
    println!("{:?} {}", c, c.is_empty());
    let d: BinaryHeap<i32> = BinaryHeap::default();
    println!("{:?}", d);

    let mut heap: BinaryHeap<D> = BinaryHeap::new();
    for i in [3, 1, 4, 1, 5, 9, 2, 6] {
        heap.push(D(i));
    }
    heap.retain(|d| d.0 % 2 == 1);
    println!("retained {}", heap.len());
    {
        let mut it = heap.drain();
        let first = it.next();
        println!("took {}", first.as_ref().map(|d| d.0).unwrap_or(0));
        drop(it);
        println!("dropped it");
    }
    println!("left {}", heap.len());
}
