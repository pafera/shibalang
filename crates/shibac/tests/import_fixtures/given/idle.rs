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

fn pick() -> fn(i64) -> Fut { boxed }
fn async_move(n: i64) -> impl Fn(i64) -> Fut { move |x| boxed(x + n) }
#[tokio::main]
async fn main() {
    let ops = Ops { f: boxed };
    let pair = (maker, 1);
    let table = [boxed];
    let late = |x: i64| { let f = some(x); f };
    let k3 = std::convert::identity(maker);
    let _ = stream::iter(0..2).then(pair.0).count().await;
    let _ = stream::iter(0..2).then(table[0]).count().await;
    let _ = stream::iter(0..2).then(pick()).count().await;
    let _ = stream::iter(0..2).then(if true { boxed } else { boxed }).count().await;
    let _ = StreamExt::then(stream::iter(0..2), maker).count().await;
    let _ = stream::iter(0..2).then(|x| tokio::spawn(work(x))).count().await;
    let _ = stream::iter(0..2).then(|x| ops.f.clone()(x)).count().await;
    let _ = stream::iter(0..2).then(|x| { let f = maker(x); f }).count().await;
    let _ = stream::iter(0..2).then(k3).count().await;
    let _ = stream::iter(0..2).then(async_move(3)).count().await;
    let _ = stream::iter(0..2).then(|x| -> Fut { boxed(x) }).count().await;
}
