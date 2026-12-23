use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
fn main() {
    let mut m: HashMap<String, i32> = HashMap::new();
    for w in "the cat the dog the end cat".split(' ') {
        *m.entry(w.to_string()).or_insert(0) += 1;
    }
    let mut kv: Vec<(String, i32)> = m.iter().map(|(k, v)| (k.clone(), *v)).collect();
    kv.sort();
    println!("{:?}", kv);
    println!("{:?}", m.get("the"));
    println!("{:?}", m.get("zzz"));
    println!("{}", m.contains_key("cat"));
    println!("{:?}", m.remove("dog"));
    println!("{}", m.len());
    let mut keys: Vec<String> = m.keys().cloned().collect();
    keys.sort();
    println!("{:?}", keys);
    let total: i32 = m.values().sum();
    println!("{}", total);
    let mut b = BTreeMap::new();
    b.insert(3, "c");
    b.insert(1, "a");
    b.insert(2, "b");
    println!("{:?}", b);
    println!("{:?}", b.iter().next());
    let hs: HashSet<i32> = [1, 2, 3, 2, 1].into_iter().collect();
    let mut hv: Vec<_> = hs.into_iter().collect();
    hv.sort();
    println!("{:?}", hv);
    let bs: BTreeSet<char> = "hello".chars().collect();
    println!("{:?}", bs);
    let mut e: HashMap<i32, Vec<i32>> = HashMap::new();
    for i in 0..6 {
        e.entry(i % 3).or_default().push(i);
    }
    let mut ev: Vec<_> = e.into_iter().collect();
    ev.sort();
    println!("{:?}", ev);
}
