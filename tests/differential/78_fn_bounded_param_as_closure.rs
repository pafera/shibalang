// A parameter bounded `Fn`/`FnMut` is passed on wherever a closure goes.
use std::cmp::Ordering;

fn ap<T, U, F: Fn(T) -> U>(v: Vec<T>, f: F) -> Vec<U> {
    v.into_iter().map(f).collect()
}

fn ap_mut<T, U, F>(v: Vec<T>, f: F) -> Vec<U>
where
    F: FnMut(T) -> U,
{
    let m = v.into_iter().map(f);
    m.collect()
}

fn keep<T, P: FnMut(&T) -> bool>(v: Vec<T>, p: P) -> Vec<T> {
    v.into_iter().filter(p).collect()
}

fn each<T, F: FnMut(T)>(v: Vec<T>, f: F) {
    v.into_iter().for_each(f)
}

fn srt<T, F: FnMut(&T, &T) -> Ordering>(mut v: Vec<T>, f: F) -> Vec<T> {
    v.sort_by(f);
    v
}

fn lens<F: Fn(&str) -> usize>(words: &[&str], f: F) -> usize {
    words.iter().map(|w| f(w)).sum::<usize>() + words.iter().copied().map(f).max().unwrap_or(0)
}

fn opt<T, U, F: FnOnce(T) -> U>(x: Option<T>, f: F) -> Option<U> {
    x.map(f)
}

fn doubler() -> impl Fn(i32) -> i32 {
    |x| x * 2
}

fn main() {
    println!("{:?}", ap(vec![1, 2, 3], |x| x * 10));
    println!("{:?}", ap(vec!["a", "bc"], |s: &str| s.len()));
    let mut n = 0;
    println!("{:?}", ap_mut(vec![5, 6], |x| {
        n += 1;
        x + n
    }));
    println!("{:?}", keep(vec![1, 2, 3, 4], |x| x % 2 == 0));
    let mut total = 0;
    each(vec![1, 2, 3], |x| total += x);
    println!("{}", total);
    println!("{:?}", srt(vec![3, 1, 2], |a, b| b.cmp(a)));
    println!("{}", lens(&["ab", "cde"], |s| s.len()));
    println!("{:?}", opt(Some(4), |x| x + 1));
    let v: Vec<i32> = vec![1, 2].into_iter().map(doubler()).collect();
    println!("{:?}", v);
}
