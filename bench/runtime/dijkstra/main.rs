use std::cmp::Ordering;
use std::collections::BinaryHeap;

#[derive(PartialEq, Eq)]
struct Entry {
    cost: i64,
    node: usize,
}

impl PartialOrd for Entry {
    fn partial_cmp(&self, other: &Entry) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Entry {
    fn cmp(&self, other: &Entry) -> Ordering {
        other.cost.cmp(&self.cost).then(other.node.cmp(&self.node))
    }
}

fn next(seed: &mut i64) -> i64 {
    *seed = (*seed * 1103515245 + 12345) % 2147483648;
    *seed / 65536
}

fn relax(dist: &mut Vec<i64>, heap: &mut BinaryHeap<Entry>, cost: &Vec<i64>, from: i64, to: usize) {
    let candidate = from + cost[to];
    if candidate < dist[to] {
        dist[to] = candidate;
        heap.push(Entry { cost: candidate, node: to });
    }
}

fn main() {
    let side: usize = 2000;
    let mut seed: i64 = 5;
    let mut cost: Vec<i64> = Vec::with_capacity(side * side);
    for _ in 0..side * side {
        cost.push(next(&mut seed) % 9 + 1);
    }
    let mut dist: Vec<i64> = Vec::with_capacity(side * side);
    for _ in 0..side * side {
        dist.push(i64::MAX);
    }
    let mut heap: BinaryHeap<Entry> = BinaryHeap::new();
    dist[0] = 0;
    heap.push(Entry { cost: 0, node: 0 });
    while let Some(top) = heap.pop() {
        if top.cost > dist[top.node] {
            continue;
        }
        let x = top.node % side;
        let y = top.node / side;
        if x > 0 {
            relax(&mut dist, &mut heap, &cost, top.cost, top.node - 1);
        }
        if x + 1 < side {
            relax(&mut dist, &mut heap, &cost, top.cost, top.node + 1);
        }
        if y > 0 {
            relax(&mut dist, &mut heap, &cost, top.cost, top.node - side);
        }
        if y + 1 < side {
            relax(&mut dist, &mut heap, &cost, top.cost, top.node + side);
        }
    }
    let mut total: i64 = 0;
    let mut farthest: i64 = 0;
    for d in dist.iter() {
        total += *d;
        if *d > farthest {
            farthest = *d;
        }
    }
    println!("corner {} farthest {} total {}", dist[side * side - 1], farthest, total);
}
