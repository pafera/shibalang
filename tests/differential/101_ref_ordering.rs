use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, HashMap, HashSet};

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct P {
    name: String,
    age: u32,
}

fn main() {
    let names = vec![String::from("pear"), String::from("apple"), String::from("pear")];
    let mut refs: Vec<&String> = names.iter().collect();
    refs.sort();
    refs.dedup();
    println!("{:?}", refs);
    let key = String::from("pear");
    println!("{} {:?}", refs.contains(&&key), refs.binary_search(&&key));

    let pairs = vec![(2u32, String::from("b")), (1, String::from("z")), (2, String::from("a"))];
    let mut prefs: Vec<&(u32, String)> = pairs.iter().collect();
    prefs.sort();
    println!("{:?} {}", prefs, prefs[0] < prefs[1]);
    println!("{:?}", pairs.iter().max());

    let people = vec![
        P { name: "b".to_string(), age: 3 },
        P { name: "a".to_string(), age: 9 },
    ];
    let mut ps: Vec<&P> = people.iter().collect();
    ps.sort();
    println!("{:?}", ps);
    ps.sort_by_key(|p| &p.name);
    println!("{:?} {:?}", ps.iter().max(), people.iter().min_by_key(|p| p.age));
    println!("{}", people.iter().max() == Some(&people[0]));
    let set: HashSet<&P> = people.iter().collect();
    println!("{}", set.contains(&&people[1]));

    let mut counts: BTreeMap<&String, u32> = BTreeMap::new();
    let mut hashed: HashMap<&String, u32> = HashMap::new();
    for w in &names {
        *counts.entry(w).or_insert(0) += 1;
        *hashed.entry(w).or_insert(0) += 1;
    }
    let mut hv: Vec<_> = hashed.into_iter().collect();
    hv.sort();
    println!("{:?} {:?}", counts, hv);

    let mut heap: BinaryHeap<&(u32, String)> = pairs.iter().collect();
    println!("{:?}", heap.pop());
    let mut rheap = BinaryHeap::new();
    for p in &pairs {
        rheap.push(Reverse(p));
    }
    println!("{:?}", rheap.pop().map(|r| r.0));

    let nums = vec![3u64, 1, 2];
    let r: Vec<&u64> = nums.iter().collect();
    let mut rr: Vec<&&u64> = r.iter().collect();
    rr.sort();
    let s = String::from("hi");
    let a = &&s;
    println!("{:?} {} {:?} {}", rr, a, a, a == &&String::from("hi"));

    let first: Option<&String> = names.first();
    println!("{} {}", first == names.iter().next(), first < names.last());

    let (mut x, mut y) = (1, 2);
    let (mx, my) = (&mut x, &mut y);
    println!("{} {} {:?}", mx < my, mx == my, mx.cmp(&my));

    // `&&"ha"` where `&&str` is expected derefs once (`&'static str`).
    let w: &&str = &"hi";
    let y = &"ha";
    let z: &&str = &y;
    println!("{:?} {}", w.cmp(&&"ha"), z);
}
