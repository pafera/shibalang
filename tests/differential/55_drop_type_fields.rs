// What may be done with the fields of a type that has its own `Drop`
// (moving one out is E0509 under rustc and E0811 under shiba): read a `Copy`
// field, clone one, swap one out through `&mut`, move the whole value, and
// take apart a type without `Drop` that holds one.
use std::mem;

struct Guard {
    name: String,
    n: i32,
}

impl Drop for Guard {
    fn drop(&mut self) {
        println!("drop {} {}", self.name, self.n);
    }
}

struct Plain {
    name: String,
    g: Guard,
}

fn give(g: Guard) -> Guard {
    g
}

fn main() {
    let g = Guard { name: "a".to_string(), n: 1 };
    let n = g.n;
    let name = g.name.clone();
    println!("{} {}", n, name);
    let mut h = Guard { name: "b".to_string(), n: 2 };
    let taken = mem::take(&mut h.name);
    let old = mem::replace(&mut h.n, 9);
    println!("taken {} {}", taken, old);
    let p = Plain { name: "p".to_string(), g: Guard { name: "c".to_string(), n: 3 } };
    let Plain { name: label, g: inner } = p;
    println!("{}", label);
    let back = give(inner);
    println!("back {}", back.n);
    drop(back);
    let mut slot = Some(Guard { name: "d".to_string(), n: 4 });
    if let Some(found) = slot.take() {
        println!("found {}", found.name.len());
    }
    println!("end {}", slot.is_none());
}
