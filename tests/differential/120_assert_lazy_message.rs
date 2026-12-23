use std::cell::Cell;

fn note(n: &Cell<u32>) -> String {
    n.set(n.get() + 1);
    format!("msg{}", n.get())
}

fn side(order: &Cell<u32>, v: i32, tag: u32) -> i32 {
    order.set(order.get() * 10 + tag);
    v
}

fn main() {
    let n = Cell::new(0);
    assert!(1 + 1 == 2, "{}", note(&n));
    assert_eq!(2, 2, "{}", note(&n));
    assert_ne!(2, 3, "{}", note(&n));
    assert!(true, "{}", format!("{}", note(&n)));
    println!("passing: {}", n.get());
    let order = Cell::new(0);
    assert_eq!(side(&order, 1, 1), side(&order, 1, 2), "{}", note(&n));
    println!("order: {} count: {}", order.get(), n.get());
}
