// A closure calling `x.into()` in a method of a generic impl that
// returns `impl Trait` (the opaque type lacked the impl's parameters).
trait Tr {
    fn items(&self) -> impl Iterator<Item = i64>;
}

struct S<T> {
    v: Vec<T>,
}

impl<T> Tr for S<T>
where
    T: Into<i64> + Copy,
{
    fn items(&self) -> impl Iterator<Item = i64> {
        self.v.iter().map(|x| (*x).into())
    }
}

impl<T> S<T>
where
    T: Into<i64> + Copy,
{
    fn own(&self) -> impl Iterator<Item = i64> {
        let v: Vec<i64> = self.v.iter().map(|x| (*x).into()).collect();
        v.into_iter().map(|x| x * 2)
    }
    fn gen<U>(&self, u: Vec<U>) -> impl Iterator<Item = i64>
    where
        U: Into<i64>,
    {
        u.into_iter().map(|x| x.into())
    }
    fn both<U>(&self, u: Vec<U>) -> impl Iterator<Item = (T, U)> {
        let v: Vec<T> = self.v.iter().copied().collect();
        v.into_iter().zip(u)
    }
}

fn f<T: Into<i64>>(v: Vec<T>) -> impl Iterator<Item = i64> {
    v.into_iter().map(|x| x.into())
}

fn total<X>(x: &X) -> i64
where
    X: Tr,
{
    x.items().sum()
}

fn main() {
    let s = S { v: vec![1i32, 2] };
    println!("{}", total(&s));
    println!("{}", s.items().sum::<i64>());
    println!("{}", s.own().sum::<i64>());
    println!("{}", s.gen(vec![5u8]).sum::<i64>());
    let s2 = S { v: vec![1u8, 2] };
    println!("{}", total(&s2));
    println!("{:?}", s2.both(vec!["a", "b"]).collect::<Vec<_>>());
    println!("{}", f(vec![1i32, 2, 3]).sum::<i64>());
}
