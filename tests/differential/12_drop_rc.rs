use std::cell::RefCell;
use std::rc::Rc;
struct D(&'static str);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn main() {
    let a = Rc::new(D("rc"));
    let b = Rc::clone(&a);
    println!("count {}", Rc::strong_count(&a));
    drop(a);
    println!("dropped a");
    println!("count {}", Rc::strong_count(&b));
    drop(b);
    println!("dropped b");
    let c = Rc::new(RefCell::new(Some(D("cell"))));
    let c2 = c.clone();
    *c.borrow_mut() = Some(D("cell2"));
    println!("replaced");
    c2.borrow_mut().take();
    println!("taken");
    let mut list: Vec<Rc<D>> = Vec::new();
    list.push(Rc::new(D("l0")));
    list.push(Rc::new(D("l1")));
    let keep = list[1].clone();
    drop(list);
    println!("list gone");
    drop(keep);
    println!("end");
}
