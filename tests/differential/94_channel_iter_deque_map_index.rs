use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::mpsc;
use std::sync::{Mutex, RwLock};

fn main() {
    let (tx, rx) = mpsc::channel::<u32>();
    for v in [1, 2, 3] {
        tx.send(v).unwrap();
    }
    let mut got: Vec<u32> = rx.try_iter().collect();
    println!("{:?}", got);
    tx.send(4).unwrap();
    tx.send(5).unwrap();
    drop(tx);
    got = rx.iter().collect();
    println!("{:?}", got);

    let (tx, rx) = mpsc::channel::<u32>();
    tx.send(6).unwrap();
    drop(tx);
    for v in &rx {
        println!("{}", v);
    }
    let (tx, rx) = mpsc::channel::<u32>();
    tx.send(7).unwrap();
    drop(tx);
    for v in rx {
        println!("{}", v);
    }

    let m = Mutex::new(vec![1, 2]);
    println!("{:?}", m.lock().unwrap());
    let rw = RwLock::new(String::from("cfg"));
    println!("{:?}", rw.read().unwrap());
    println!("{}", rw.read().unwrap());
    println!("{:?}", rw.write().unwrap());
    println!("{}", rw.write().unwrap());
    let n = Mutex::new(5);
    println!("{}", n.lock().unwrap());
    println!("{:?}", n.lock().unwrap());

    let mut q = VecDeque::from(vec![1, 2, 3, 4]);
    q.rotate_left(1);
    println!("{:?}", q);
    q.rotate_right(3);
    println!("{:?}", q);
    q.rotate_left(4);
    println!("{:?}", q);
    q.rotate_right(0);
    q.rotate_right(4);
    println!("{:?}", q);

    let mut hm: HashMap<String, i32> = HashMap::new();
    hm.insert("k".to_string(), 2);
    let key = String::from("k");
    println!("{} {}", hm["k"], hm[&key]);
    let mut bm: BTreeMap<String, i32> = BTreeMap::new();
    bm.insert("a".to_string(), 9);
    println!("{} {}", bm["a"], bm[&"a".to_string()]);
    let mut im: HashMap<i32, i32> = HashMap::new();
    im.insert(1, 10);
    println!("{}", im[&1]);
}
