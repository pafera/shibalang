use futures::{stream, StreamExt};
use std::future::Future;

struct Mine;

impl Mine {
    async fn for_each<F, R>(&self, f: F) -> i64
    where
        F: Fn(i64) -> R,
        R: Future<Output = i64>,
    {
        let one = f(1).await;
        one + f(2).await
    }
    async fn get_or_init<F, R>(&self, f: F) -> i64
    where
        F: FnOnce() -> R,
        R: Future<Output = i64>,
    {
        f().await
    }
}

async fn all<T, R>(s: T)
where
    T: Fn() -> R,
    R: Future<Output = Mine>,
{
    let k = |x: i64| async move { x * 10 };
    println!("{}", s().await.for_each(k).await);
}

#[tokio::main]
async fn main() {
    let mut n = 0i64;
    let mut k = move |x: i64| {
        n += 1;
        let m = n + x * 0;
        async move { m }
    };
    let v: Vec<i64> = stream::iter(0..3).then(&mut k).collect().await;
    println!("{v:?}");
    let v: Vec<i64> = stream::iter(0..3).then(&mut k).collect().await;
    println!("{v:?} {}", k(0).await);
    let mut n = 0i64;
    let mut g = move |a: i64, x: i64| {
        n += 1;
        let m = n;
        async move { a + m + x }
    };
    let one = stream::iter(0..3).fold(0, &mut g).await;
    println!("{one} {}", stream::iter(0..3).fold(0, &mut g).await);
    let mut n = 0i64;
    let mut w = move |x: &i64| {
        n += x;
        let m = n;
        async move { m < 4 }
    };
    println!("{}", stream::iter(0..9).take_while(&mut w).count().await);
    println!("{}", stream::iter(0..9).take_while(&mut w).count().await);
    let mut n = 0i64;
    let mut e = move |x: i64| {
        n += x;
        let m = n;
        async move { println!("each {m}") }
    };
    stream::iter(1..3).for_each(&mut e).await;
    stream::iter(1..3).for_each(&mut e).await;
    let k = |x: i64| async move { x * 10 };
    println!("{:?}", stream::iter(0..3).then(&k).collect::<Vec<_>>().await);
    println!("{}", Mine.for_each(k).await);
    println!("{}", Mine.for_each(&k).await);
    println!("{}", Mine.for_each(|x| async move { x * 10 }).await);
    let z = || async { 7 };
    println!("{}", Mine.get_or_init(z).await);
    all(|| async { Mine }).await;
}
