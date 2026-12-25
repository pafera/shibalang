//! Futures that catch a panic, commands kept for later and streams behind an alias.

use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::time::Duration;

use futures::{Stream, StreamExt};
use tokio::process::Command;

type Body = Pin<Box<dyn Stream<Item = Result<u32, String>> + Send>>;

async fn divide(a: u32, b: &u32) -> u32 {
    if *b == 0 {
        panic!("no division by zero");
    }
    a / b
}

fn text<E>(caught: Result<u32, E>) -> String {
    match caught {
        Ok(n) => format!("{n}"),
        Err(_) => "caught".to_string(),
    }
}

async fn guarded(a: u32, b: u32) -> String {
    use futures::FutureExt;
    text(AssertUnwindSafe(divide(a, &b)).catch_unwind().await)
}

async fn guarded_block(b: u32) -> String {
    use futures::FutureExt;
    let caught = AssertUnwindSafe(async move {
        let n = divide(9, &b).await;
        n + 1
    })
    .catch_unwind()
    .await;
    text(caught)
}

fn echo(what: &str, last: u32) -> Command {
    let mut command = Command::new("echo");
    command.arg(what).arg(last.to_string());
    command
}

fn limited(body: impl Stream<Item = Result<u32, String>> + Send, most: u32) -> impl Stream<Item = Result<u32, String>> + Send {
    body.map(move |n| match n {
        Ok(n) if n > most => Err(format!("{n} is over {most}")),
        n => n,
    })
}

async fn open(count: u32) -> Result<Body, String> {
    if count == 0 {
        return Err("empty".to_string());
    }
    let body = futures::stream::iter((0..count).map(Ok));
    Ok(Box::pin(limited(Box::pin(body), 2)))
}

async fn sum(mut body: Body) -> Result<u32, String> {
    let mut sum = 0;
    while let Some(n) = body.next().await {
        sum += n?;
    }
    Ok(sum)
}

fn counted(left: u32) -> Body {
    Box::pin(futures::stream::try_unfold(left, |left| async move {
        if left == 0 {
            return Ok::<_, String>(None);
        }
        Ok(Some((left, left - 1)))
    }))
}

#[tokio::main]
async fn main() {
    std::panic::set_hook(Box::new(|_| {}));
    println!("{} {}", guarded(6, 3).await, guarded(6, 0).await);
    println!("{} {}", guarded_block(3).await, guarded_block(0).await);

    let child = echo("one", 1).output();
    let out = tokio::time::timeout(Duration::from_secs(20), child).await;
    println!("{:?}", String::from_utf8(out.unwrap().unwrap().stdout));
    let mut kept = echo("two", 2);
    let child = kept.output();
    println!("{:?}", String::from_utf8(child.await.unwrap().stdout));

    println!("{:?} {:?}", sum(open(3).await.unwrap()).await, sum(open(4).await.unwrap()).await);
    let mut body = open(2).await.unwrap();
    println!("{:?}", body.next().await);
    let rest = body.collect::<Vec<_>>().await;
    println!("{rest:?} {:?}", open(0).await.err());
    println!("{:?}", sum(counted(4)).await);
}
