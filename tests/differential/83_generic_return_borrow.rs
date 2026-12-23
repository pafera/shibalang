// A generic return type cannot carry a borrow of a local.
use std::sync::Mutex;

fn with<T, R, F>(m: &Mutex<T>, f: F) -> R
where
    F: FnOnce(&T) -> R,
{
    let guard = m.lock().unwrap();
    f(&guard)
}

fn twice<T, R, F>(v: &Vec<T>, f: F) -> (R, R)
where
    F: Fn(&T) -> R,
{
    (f(&v[0]), f(&v[0]))
}

fn main() {
    let m = Mutex::new(vec![1, 2, 3]);
    let len = with(&m, |v| v.len());
    let sum: i32 = with(&m, |v| v.iter().sum());
    let tail = with(&m, |v| v[1..].to_vec());
    let (a, b) = twice(&vec![7, 8], |x| x * 2);
    println!("{} {} {:?} {} {}", len, sum, tail, a, b);
}
