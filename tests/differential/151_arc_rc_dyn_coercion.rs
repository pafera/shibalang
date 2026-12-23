use std::rc::Rc;
use std::sync::Arc;

trait Shape {
    fn area(&self) -> u32;
    fn name(&self) -> String;
}

struct Sq {
    side: u32,
}

impl Shape for Sq {
    fn area(&self) -> u32 {
        self.side * self.side
    }
    fn name(&self) -> String {
        format!("sq{}", self.side)
    }
}

impl Drop for Sq {
    fn drop(&mut self) {
        println!("drop sq{}", self.side);
    }
}

struct Wide {
    big: u128,
}

impl Shape for Wide {
    fn area(&self) -> u32 {
        (self.big % 1000) as u32
    }
    fn name(&self) -> String {
        "wide".to_string()
    }
}

fn total(shapes: &[Arc<dyn Shape + Send + Sync>]) -> u32 {
    shapes.iter().map(|s| s.area()).sum()
}

fn describe(s: Rc<dyn Shape>) -> String {
    format!("{}:{}", s.name(), s.area())
}

fn main() {
    let a: Arc<dyn Shape + Send + Sync> = Arc::new(Sq { side: 3 });
    let b = a.clone();
    let c = Arc::clone(&a);
    println!("{} {} {}", a.area(), b.name(), Arc::strong_count(&c));
    println!("{}", Arc::ptr_eq(&a, &b));
    let v: Vec<Arc<dyn Shape + Send + Sync>> = vec![a, Arc::new(Wide { big: 12345 })];
    println!("{}", total(&v));
    drop(v);
    drop(b);
    println!("c left");
    drop(c);
    let r: Rc<dyn Shape> = Rc::new(Sq { side: 5 });
    let r2 = r.clone();
    println!("{} {} {}", r2.area(), r.name(), Rc::strong_count(&r));
    let w = Rc::downgrade(&r);
    println!("{}", describe(r2));
    drop(r);
    println!("{}", w.upgrade().is_none());
    let mut slot: Option<Arc<dyn Shape>> = None;
    println!("{}", slot.is_none());
    slot = Some(Arc::new(Sq { side: 7 }));
    println!("{}", slot.as_ref().map(|s| s.area()).unwrap_or(0));
    let handle = {
        let shared: Arc<dyn Shape + Send + Sync> = Arc::new(Sq { side: 2 });
        let moved = Arc::clone(&shared);
        std::thread::spawn(move || moved.area()).join().unwrap() + shared.area()
    };
    println!("{}", handle);
}
