// `Arc`/`Rc` `get_mut`, `make_mut` (clone when shared, move when only
// `Weak`s remain), `downgrade`/`upgrade`, counts, `try_unwrap`, `into_inner`;
// drops run once, in Rust's order.
use std::rc::{self, Rc};
use std::sync::{self, Arc};
use std::thread;

struct Loud {
    n: i32,
}
impl Drop for Loud {
    fn drop(&mut self) {
        println!("drop {}", self.n);
    }
}
impl Clone for Loud {
    fn clone(&self) -> Loud {
        Loud { n: self.n + 10 }
    }
}

struct Node {
    name: String,
    parent: rc::Weak<Node>,
}

fn arc_part() {
    let mut a = Arc::new(Loud { n: 1 });
    let w = Arc::downgrade(&a);
    println!("counts {} {}", Arc::strong_count(&a), Arc::weak_count(&a));
    println!("get_mut with weak: {}", Arc::get_mut(&mut a).is_none());
    Arc::make_mut(&mut a).n = 5;
    println!("old weak dead: {} {}", w.upgrade().is_none(), w.strong_count());
    drop(w);
    println!("get_mut unique: {}", Arc::get_mut(&mut a).is_some());
    let b = a.clone();
    Arc::make_mut(&mut a).n = 7;
    println!("after clone-on-write {} {}", a.n, b.n);
    let w2 = Arc::downgrade(&b);
    let w3 = w2.clone();
    println!("weak counts {} {}", Arc::weak_count(&b), w3.weak_count());
    println!("ptr_eq {} {}", w2.ptr_eq(&w3), Arc::ptr_eq(&a, &b));
    let up = w3.upgrade().unwrap();
    println!("upgraded {} {}", up.n, Arc::strong_count(&b));
    drop(up);
    drop(b);
    println!("dangling {} {}", w2.upgrade().is_none(), w2.weak_count());
    let empty: sync::Weak<Loud> = sync::Weak::new();
    println!("new {} {}", empty.upgrade().is_none(), empty.strong_count());
    println!("{:?}", Arc::into_inner(Arc::new(3)));
    let s = Arc::new(String::from("s"));
    let s2 = s.clone();
    println!("{:?}", Arc::into_inner(s));
    println!("{:?}", Arc::try_unwrap(s2));
    let shared = Arc::new(41);
    let weak = Arc::downgrade(&shared);
    let got = thread::spawn(move || weak.upgrade().map(|v| *v + 1)).join().unwrap();
    println!("from a thread {:?}", got);
}

fn rc_part() {
    let root = Rc::new(Node {
        name: String::from("root"),
        parent: rc::Weak::new(),
    });
    let leaf = Rc::new(Node {
        name: String::from("leaf"),
        parent: Rc::downgrade(&root),
    });
    println!(
        "{} -> {}",
        leaf.name,
        leaf.parent.upgrade().map(|p| p.name.clone()).unwrap_or_default()
    );
    println!("root counts {} {}", Rc::strong_count(&root), Rc::weak_count(&root));
    drop(root);
    println!("parent gone {}", leaf.parent.upgrade().is_none());
    let mut r = Rc::new(Loud { n: 2 });
    let rw = Rc::downgrade(&r);
    Rc::make_mut(&mut r).n = 3;
    println!("rc weak dead {}", rw.upgrade().is_none());
    let r2 = r.clone();
    Rc::make_mut(&mut r).n = 4;
    println!("rc {} {}", r.n, r2.n);
    println!("rc get_mut {}", Rc::get_mut(&mut r).is_some());
    let v = Rc::new(vec![1, 2]);
    let v2 = v.clone();
    println!("{:?}", Rc::try_unwrap(v).is_err());
    println!("{:?}", Rc::into_inner(v2));
}

fn main() {
    arc_part();
    rc_part();
}
