// `-> impl Trait` in a trait method with a default body or with type
// parameters.
trait Tr {
    fn items(&self) -> impl Iterator<Item = i32> {
        vec![1, 2].into_iter()
    }
    fn mapped<F>(&self, f: F) -> impl Iterator<Item = i32>
    where
        F: Fn(i32) -> i32,
    {
        self.items().map(move |x| f(x))
    }
    fn bare<T>(&self, t: T) -> impl Iterator<Item = T>
    where
        T: Clone;
}

struct S;

impl Tr for S {
    fn bare<T>(&self, t: T) -> impl Iterator<Item = T>
    where
        T: Clone,
    {
        vec![t.clone(), t].into_iter()
    }
}

struct T;

impl Tr for T {
    fn items(&self) -> impl Iterator<Item = i32> {
        vec![9].into_iter()
    }
    fn bare<U>(&self, t: U) -> impl Iterator<Item = U>
    where
        U: Clone,
    {
        std::iter::once(t)
    }
}

fn total<X>(x: &X) -> i32
where
    X: Tr,
{
    x.items().sum::<i32>() + x.mapped(|v| v * 100).sum::<i32>()
}

fn main() {
    println!("{:?}", S.items().collect::<Vec<_>>());
    println!("{:?}", T.items().collect::<Vec<_>>());
    println!("{:?}", S.mapped(|x| x * 10).collect::<Vec<_>>());
    println!("{:?}", T.mapped(|x| x + 1).collect::<Vec<_>>());
    println!("{:?}", S.bare("a").collect::<Vec<_>>());
    println!("{:?}", T.bare(5u8).collect::<Vec<_>>());
    println!("{} {}", total(&S), total(&T));
}
