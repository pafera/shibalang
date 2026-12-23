// `Box::leak` gives a `&'static mut` that outlives the box.
use std::sync::OnceLock;

static LIST: OnceLock<&'static Vec<i32>> = OnceLock::new();

fn main() {
    let list: &'static mut Vec<i32> = Box::leak(Box::new(vec![1]));
    list.push(2);
    list.push(3);
    println!("{:?}", list);
    let _ = LIST.set(list);
    let kept = LIST.get().unwrap();
    println!("{:?} {}", kept, kept.len());
}
