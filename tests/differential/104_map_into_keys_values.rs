use std::collections::{BTreeMap, HashMap};

struct D(i32);

impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn main() {
    let mut b: BTreeMap<String, i32> = BTreeMap::new();
    for (i, k) in ["pear", "apple", "fig", "kiwi"].iter().enumerate() {
        b.insert(k.to_string(), i as i32);
    }
    let c = b.clone();
    let keys: Vec<String> = b.into_keys().collect();
    println!("{:?}", keys);
    let vals: Vec<i32> = c.into_values().collect();
    println!("{:?} {}", vals, vals.iter().sum::<i32>());
    let mut h: HashMap<u32, String> = HashMap::new();
    for i in 0..5u32 {
        h.insert(i * 7, format!("v{i}"));
    }
    let h2 = h.clone();
    let mut ks: Vec<u32> = h.into_keys().collect();
    ks.sort();
    println!("{:?}", ks);
    let mut vs: Vec<String> = h2.into_values().collect();
    vs.sort();
    println!("{:?}", vs);
    let e: BTreeMap<i32, i32> = BTreeMap::new();
    println!("{}", e.into_values().count());
    // The other half drops as it goes; `count` drops what it counts.
    let mut d: BTreeMap<i32, D> = BTreeMap::new();
    d.insert(1, D(10));
    d.insert(2, D(20));
    let mut it = d.into_keys();
    println!("{:?}", it.next());
    println!("{:?}", it.next());
    let mut d: HashMap<i32, D> = HashMap::new();
    d.insert(3, D(30));
    println!("{}", d.into_values().count());
}
