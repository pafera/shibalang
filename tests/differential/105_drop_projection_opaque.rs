// A value whose type is an associated type or an `impl Trait` is dropped.
#[derive(Debug)]
struct D(&'static str);

impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

fn count<I: Iterator>(mut it: I) -> usize {
    let mut n = 0;
    loop {
        match it.next() {
            Some(_) => n += 1,
            None => return n,
        }
    }
}

fn make(name: &'static str) -> impl std::fmt::Debug {
    D(name)
}

fn main() {
    println!("{}", count(vec![D("a"), D("b")].into_iter()));
    println!("{}", vec![D("c")].into_iter().count());
    let kept = make("d");
    println!("{:?}", kept);
    let _ = make("e");
    println!("end");
}
