// `BTreeMap::range`/`range_mut`, `BTreeSet::range`, `RangeBounds`,
// `Bound`, `Range::contains`, and `drain`/`replace_range` over any range.
use std::collections::{BTreeMap, BTreeSet};
use std::ops::{Bound, RangeBounds};

fn main() {
    let mut m: BTreeMap<i32, &str> = BTreeMap::new();
    m.insert(1, "a");
    m.insert(3, "c");
    m.insert(5, "e");
    m.insert(7, "g");
    m.insert(9, "i");
    println!("{:?}", m.range(2..).collect::<Vec<_>>());
    println!("{:?}", m.range(..=5).collect::<Vec<_>>());
    println!("{:?}", m.range(2..7).collect::<Vec<_>>());
    println!("{:?}", m.range(3..=7).collect::<Vec<_>>());
    println!("{:?}", m.range(..3).collect::<Vec<_>>());
    println!("{}", m.range(..).count());
    println!("{:?}", m.range((Bound::Excluded(3), Bound::Included(9))).collect::<Vec<_>>());
    println!("{:?}", m.range((Bound::Unbounded, Bound::Excluded(5))).collect::<Vec<_>>());
    println!("{:?}", m.range(3..8).rev().collect::<Vec<_>>());
    let mut it = m.range(3..8);
    println!("{:?} {:?} {:?}", it.next_back(), it.next(), it.next());
    println!("{:?} {:?}", m.range(4..).next(), m.range(..4).next_back());
    println!("{:?}", m.range(10..).next());
    let (a, b) = (2, 6);
    println!("{:?}", m.range(a..b).next());
    println!("{}", m.range((Bound::Included(3), Bound::Excluded(3))).count());
    println!("{}", m.range((Bound::Excluded(3), Bound::Included(3))).count());
    for (_, v) in m.range_mut(5..) {
        *v = "z";
    }
    println!("{:?}", m);
    let mut counts: BTreeMap<u64, u64> = BTreeMap::new();
    for k in 0..10 {
        counts.insert(k * 2, 0);
    }
    for (k, v) in counts.range_mut(4..=10).rev() {
        *v = *k * 10;
    }
    println!("{:?}", counts);

    let mut s: BTreeSet<String> = BTreeSet::new();
    for w in ["a", "b", "c", "d"] {
        s.insert(w.to_string());
    }
    println!("{:?}", s.range("b".to_string()..).collect::<Vec<_>>());
    println!("{:?}", s.range(.."c".to_string()).next_back());
    println!(
        "{:?}",
        s.range::<str, _>((Bound::Excluded("a"), Bound::Included("c"))).collect::<Vec<_>>()
    );
    let mut sm: BTreeMap<String, i32> = BTreeMap::new();
    sm.insert("x".to_string(), 1);
    sm.insert("y".to_string(), 2);
    println!("{:?}", sm.range::<str, _>((Bound::Included("y"), Bound::Unbounded)).collect::<Vec<_>>());
    println!("{}", sm.range::<str, _>(..).count());
    let t: BTreeSet<i32> = (1..10).collect();
    println!("{:?}", t.range(3..=5).rev().collect::<Vec<_>>());

    let r = 3..7;
    println!("{:?} {:?}", r.start_bound(), r.end_bound());
    println!("{:?} {:?}", (..=4).start_bound(), (..=4).end_bound());
    println!("{} {} {}", (1..5).contains(&3), (1..=5).contains(&6), (..3).contains(&3));
    println!("{} {}", (2..).contains(&6), (..).contains(&6));
    println!("{}", (1.0..2.0).contains(&1.5));
    println!("{}", (Bound::Excluded(2), Bound::Unbounded).contains(&2));
    println!("{}", Bound::Included(3) == Bound::Included(3));

    let mut v: Vec<i32> = (1..=8).collect();
    let d: Vec<i32> = v.drain(..=1).collect();
    println!("{:?} {:?}", d, v);
    let d: Vec<i32> = v.drain(1..).collect();
    println!("{:?} {:?}", d, v);
    let d: Vec<i32> = v.drain(..).collect();
    println!("{:?} {:?}", d, v);
    let mut w: Vec<i32> = (1..=6).collect();
    let d: Vec<i32> = w.drain((Bound::Excluded(1), Bound::Included(3))).collect();
    println!("{:?} {:?}", d, w);
    let mut text = String::from("hello world");
    let d: String = text.drain(..=4).collect();
    println!("{:?} {:?}", d, text);
    text.replace_range(1.., "x");
    println!("{}", text);

    println!("{:?}", m.range(5..2).count());
}
