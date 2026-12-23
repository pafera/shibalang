// `collection.extend(iter)` on Vec, String, HashMap, BTreeMap, sets, VecDeque.
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};

fn main() {
    let mut v = vec![1, 2];
    v.extend(vec![3, 4]);
    v.extend(5..7);
    v.extend([7, 8].iter().map(|x| x * 2));
    println!("{:?}", v);

    let mut s = String::from("a");
    s.extend(['b', 'c']);
    s.extend(vec!["de", "f"]);
    s.extend(vec![String::from("g")]);
    s.extend("hi".chars());
    println!("{}", s);

    let mut m: HashMap<i32, &str> = HashMap::new();
    m.extend(vec![(1, "one"), (2, "two")]);
    m.extend([(2, "deux")]);
    println!("{} {} {}", m.len(), m[&1], m[&2]);

    let mut b: BTreeMap<i32, i32> = BTreeMap::new();
    b.extend([(3, 9), (1, 1)]);
    b.extend((5..7).map(|i| (i, i * i)));
    println!("{:?}", b);

    let mut hs: HashSet<i32> = HashSet::new();
    hs.extend([3, 1, 3]);
    let mut hv: Vec<_> = hs.into_iter().collect();
    hv.sort();
    println!("{:?}", hv);

    let mut bs: BTreeSet<char> = BTreeSet::new();
    bs.extend("hello".chars());
    println!("{:?}", bs);

    let mut d: VecDeque<i32> = VecDeque::new();
    d.extend(1..4);
    println!("{:?}", d);
}
