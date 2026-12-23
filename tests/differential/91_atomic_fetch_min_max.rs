use std::sync::atomic::{AtomicI32, AtomicU64, AtomicUsize, Ordering};

fn main() {
    let hi = AtomicI32::new(-100);
    let lo = AtomicU64::new(1000);
    let u = AtomicUsize::new(5);
    println!("{} {}", hi.fetch_max(-20, Ordering::SeqCst), hi.load(Ordering::SeqCst));
    println!("{} {}", hi.fetch_min(-90, Ordering::SeqCst), hi.load(Ordering::SeqCst));
    println!("{} {}", lo.fetch_min(451, Ordering::SeqCst), lo.load(Ordering::SeqCst));
    println!("{} {}", lo.fetch_max(2000, Ordering::SeqCst), lo.load(Ordering::SeqCst));
    println!("{} {}", u.fetch_max(9, Ordering::SeqCst), u.fetch_min(2, Ordering::SeqCst));
    println!("{}", u.load(Ordering::SeqCst));
}
