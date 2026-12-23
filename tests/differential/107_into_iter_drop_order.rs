// A partially consumed `into_iter`/`drain` drops what is left front to
// back, as Rust does (Vec, VecDeque, Option, arrays, BTreeMap, BTreeSet).
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
#[derive(Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct D(u32);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn main() {
    println!("vec");
    {
        let mut it = vec![D(1), D(2), D(3), D(4)].into_iter();
        let _a = it.next();
        println!("took");
        drop(it);
        println!("after");
    }
    println!("vec back");
    {
        let mut it = vec![D(1), D(2), D(3), D(4)].into_iter();
        let _a = it.next_back();
        drop(it);
    }
    println!("vec unconsumed");
    {
        let it = vec![D(1), D(2), D(3)].into_iter();
        drop(it);
    }
    println!("deque");
    {
        let mut it = VecDeque::from(vec![D(1), D(2), D(3), D(4)]).into_iter();
        let _a = it.next();
        drop(it);
    }
    println!("deque wrapped");
    {
        let mut q = VecDeque::new();
        q.push_back(D(3));
        q.push_back(D(4));
        q.push_front(D(2));
        q.push_front(D(1));
        let mut it = q.into_iter();
        let _a = it.next();
        drop(it);
    }
    println!("option");
    {
        let it = Some(D(1)).into_iter();
        drop(it);
    }
    println!("array");
    {
        let mut it = [D(1), D(2), D(3), D(4)].into_iter();
        let _a = it.next();
        drop(it);
    }
    println!("btreemap");
    {
        let mut m = BTreeMap::new();
        for i in 1..5 {
            m.insert(i, D(i));
        }
        let mut it = m.into_iter();
        let _a = it.next();
        drop(it);
    }
    println!("btreemap values");
    {
        let mut m = BTreeMap::new();
        for i in 1..5 {
            m.insert(i, D(i));
        }
        let mut it = m.into_values();
        let _a = it.next();
        drop(it);
    }
    println!("btreeset");
    {
        let mut m = BTreeSet::new();
        for i in 1..5 {
            m.insert(D(i));
        }
        let mut it = m.into_iter();
        let _a = it.next();
        drop(it);
    }
    println!("hashmap one");
    {
        let mut m = HashMap::new();
        m.insert(1, D(1));
        let it = m.into_iter();
        drop(it);
    }
    println!("drain");
    {
        let mut v = vec![D(1), D(2), D(3), D(4), D(5)];
        {
            let mut d = v.drain(1..4);
            let _a = d.next();
            drop(d);
        }
        println!("left {}", v.len());
    }
    println!("vec drop");
    {
        let v = vec![D(1), D(2), D(3)];
        drop(v);
    }
    println!("end");
}
