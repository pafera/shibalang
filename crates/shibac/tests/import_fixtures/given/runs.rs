use futures::{future::join_all, stream, StreamExt, TryStreamExt};
use std::future::Future;
use std::pin::Pin;

type Fut = Pin<Box<dyn Future<Output = i64> + Send>>;

async fn work(x: i64) -> i64 {
    println!("work {x}");
    x + 1
}

async fn done(x: i64) {
    println!("done {x}");
}

async fn some(x: i64) -> Option<i64> {
    println!("some {x}");
    Some(x)
}

async fn even(x: &i64) -> bool {
    println!("even {x}");
    x % 2 == 0
}

fn maker(x: i64) -> impl Future<Output = i64> {
    async move { work(x).await }
}

fn boxed(x: i64) -> Fut {
    Box::pin(async move { work(x).await })
}

struct Ops {
    f: fn(i64) -> Fut,
}

struct Gen<F> {
    g: F,
}

impl<F, R> Gen<F>
where
    F: Fn(i64) -> R,
    R: Future<Output = i64>,
{
    async fn all(&self) -> Vec<i64> {
        stream::iter(0..2).then(&self.g).collect().await
    }
    async fn each(self) -> Vec<i64> {
        stream::iter(0..2).then(self.g).collect().await
    }
}

async fn given<F, R>(f: F) -> Vec<i64>
where
    F: Fn(i64) -> R,
    R: Future<Output = i64>,
{
    stream::iter(0..2).then(f).collect().await
}

async fn retry<F, R>(f: F) -> i64
where
    F: Fn(i64) -> R,
    R: Future<Output = i64>,
{
    f(1).await;
    f(2).await
}

#[tokio::main]
async fn main() {
    println!("literal");
    let _: Vec<_> = stream::iter(0..2).then(|x| async move { work(x).await }).collect().await;
    println!("var");
    let k = |x: i64| async move { work(x).await };
    println!("{}", stream::iter(0..2).then(k).count().await);
    println!("var2");
    let k2 = |x: i64| work(x);
    println!("{}", stream::iter(0..2).then(k2).count().await);
    println!("mut");
    let mut n = 0;
    let m = |x: i64| { n += x; let n = n; async move { work(n).await } };
    println!("{}", stream::iter(1..3).then(m).count().await);
    println!("boxed var");
    let b = |x: i64| -> Fut { Box::pin(async move { work(x).await }) };
    println!("{}", stream::iter(0..2).then(b).count().await);
    println!("block var");
    let c = |x: i64| { println!("made {x}"); work(x) };
    println!("{}", stream::iter(0..2).then(c).count().await);
    println!("named");
    println!("{}", stream::iter(0..2).then(work).count().await);
    println!("maker");
    println!("{}", stream::iter(0..2).then(maker).count().await);
    println!("boxed");
    println!("{}", stream::iter(0..2).then(boxed).count().await);
    println!("param");
    println!("{:?}", given(k).await);
    println!("{:?}", given(maker).await);
    println!("{:?}", given(boxed).await);
    println!("{:?}", given(|x| async move { work(x).await }).await);
    println!("lazy");
    let s = stream::iter(0..2).then(k);
    println!("not yet");
    futures::pin_mut!(s);
    println!("{:?}", s.next().await);
    println!("for_each");
    let d = |x: i64| async move { done(x).await };
    stream::iter(0..2).for_each(d).await;
    stream::iter(0..2).for_each(done).await;
    println!("filter_map");
    let f = |x: i64| async move { some(x).await };
    println!("{}", stream::iter(0..2).filter_map(f).count().await);
    println!("{}", stream::iter(0..2).filter_map(some).count().await);
    println!("filter");
    let f = |x: &i64| { let x = *x; async move { even(&x).await } };
    println!("{}", stream::iter(0..3).filter(f).count().await);
    println!("fold");
    let g = |a: i64, x: i64| async move { a + work(x).await };
    println!("{}", stream::iter(0..2).fold(0, g).await);
    println!("unfold");
    let u = |x: i64| async move { if x < 2 { Some((work(x).await, x + 1)) } else { None } };
    println!("{}", stream::unfold(0, u).count().await);
    println!("buffered");
    println!("{}", stream::iter(0..2).map(k).buffered(1).collect::<Vec<_>>().await.len());
    println!("join_all");
    let _ = join_all((0..1).map(k)).await;
    let _ = join_all((0..1).map(maker)).await;
    println!("fields");
    let ops = Ops { f: boxed };
    println!("{}", stream::iter(0..2).then(ops.f).count().await);
    println!("{}", stream::iter(0..2).then(&ops.f).count().await);
    println!("{:?}", Gen { g: maker }.all().await);
    println!("{:?}", Gen { g: maker }.each().await);
    println!("retry");
    println!("{}", retry(k).await);
    println!("{}", retry(maker).await);
    println!("{}", retry(|x| work(x)).await);
    println!("literals");
    println!("{}", stream::iter(0..2).then(|x| maker(x)).count().await);
    println!("{}", stream::iter(0..2).then(|x| k(x)).count().await);
    println!("{}", stream::iter(0..2).then(|x| { println!("made {x}"); boxed(x) }).count().await);
    println!("{}", stream::iter(0..2).then(|x| Box::pin(async move { work(x).await })).count().await);
    println!("{}", stream::iter(0..2).then(|x| if x == 0 { boxed(x) } else { boxed(5) }).count().await);
    println!("{}", stream::iter(0..2).then(|x| { if x == 0 { return boxed(x); } boxed(9) }).count().await);
    println!("cell");
    let cell = tokio::sync::OnceCell::new();
    let q = || async { work(7).await };
    let _ = cell.get_or_init(q).await;
    let _ = cell.get_or_init(q).await;
    println!("try");
    let t = |x: i64| async move { work(x).await; Ok::<(), String>(()) };
    let _ = stream::iter([Ok(1), Ok(2)]).try_for_each(t).await;
    println!("take_while");
    let w = |x: &i64| { let x = *x; async move { work(x).await < 2 } };
    println!("{}", stream::iter(0..3).take_while(w).count().await);
}
