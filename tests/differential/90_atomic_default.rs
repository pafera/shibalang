use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

fn main() {
    let a = AtomicU64::default();
    a.store(a.load(Ordering::SeqCst) + 3, Ordering::SeqCst);
    let b = Arc::<AtomicBool>::default();
    println!("{} {}", a.load(Ordering::SeqCst), b.load(Ordering::SeqCst));
}
