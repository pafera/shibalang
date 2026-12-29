//! Futures that a function is given, that are pinned, and that change what is around them.
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

static DROPPED: AtomicU32 = AtomicU32::new(0);
struct Guard;
impl Drop for Guard {
    fn drop(&mut self) {
        DROPPED.fetch_add(1, Ordering::SeqCst);
    }
}

async fn cancellable<F, T>(stop: &mut broadcast::Receiver<()>, name: String, work: F) -> Result<T, String>
where
    F: Future<Output = T>,
{
    tokio::pin!(work);
    tokio::select! {
        done = &mut work => Ok(done),
        _ = stop.recv() => Err(format!("{name} stopped")),
    }
}

async fn guarded<T>(stop: &mut Option<&mut broadcast::Receiver<()>>, work: impl Future<Output = T>) -> Option<T> {
    match stop {
        Some(rx) => {
            tokio::pin!(work);
            tokio::select! {
                out = &mut work => Some(out),
                _ = rx.recv() => None,
            }
        }
        None => Some(work.await),
    }
}

/// Runs `work` for at most three rounds.
async fn rounds<T>(work: impl Future<Output = T>) -> Result<T, u32> {
    tokio::pin!(work);
    let mut round = 0;
    loop {
        round += 1;
        if round > 3 {
            return Err(round);
        }
        tokio::select! {
            biased;
            out = &mut work => return Ok(out),
            _ = tokio::time::sleep(Duration::from_millis(40)) => {}
        }
    }
}

fn tagged<F: Future>(tag: &'static str, work: F) -> impl Future<Output = (&'static str, F::Output)> {
    async move { (tag, work.await) }
}

async fn slow(n: u32, ms: u64) -> u32 {
    let _guard = Guard;
    tokio::time::sleep(Duration::from_millis(ms)).await;
    n * 2
}

trait Backend: Send + Sync {
    fn ask(&self, n: u32) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + '_>>;
}
struct Twice(Inner);
struct Inner;
impl Inner {
    async fn ask(&self, n: u32) -> Result<u32, String> {
        slow(n, 1).await;
        if n > 9 { Err(format!("{n} is too big")) } else { Ok(n * 2) }
    }
}
impl Backend for Twice {
    fn ask(&self, n: u32) -> Pin<Box<dyn Future<Output = Result<u32, String>> + Send + '_>> {
        Box::pin(async move { self.0.ask(n).await.map(|n| n + 1) })
    }
}
impl Twice {
    async fn direct(&self, n: u32) -> Result<u32, String> {
        self.0.ask(n).await.map(|n| n + 2)
    }
}

async fn turn(steer: &mut Vec<u32>, stop: &mut broadcast::Receiver<()>, n: u32) -> u32 {
    steer.push(n);
    let _ = stop.try_recv();
    n
}

async fn caught<T>(work: impl Future<Output = T>) -> T {
    work.await
}

async fn retries(steer: &mut Vec<u32>, stop: &mut broadcast::Receiver<()>) -> u32 {
    let mut sum = 0;
    for n in 0..3 {
        sum += caught(turn(steer, stop, n)).await;
    }
    sum + turn(steer, stop, 9).await
}

async fn wait_end(end: &mut Option<Pin<Box<tokio::time::Sleep>>>) {
    match end {
        Some(end) => end.as_mut().await,
        None => std::future::pending().await,
    }
}

async fn pump(mut rx: mpsc::Receiver<u32>, quiet: Duration) -> (u32, &'static str) {
    let nap = tokio::time::sleep(quiet);
    tokio::pin!(nap);
    let mut sum = 0;
    loop {
        tokio::select! {
            biased;
            _ = &mut nap => return (sum, "quiet"),
            got = rx.recv() => match got {
                Some(n) => {
                    sum += n;
                    nap.as_mut().reset(tokio::time::Instant::now() + quiet);
                }
                None => return (sum, "closed"),
            },
        }
    }
}

async fn script(ms: u64) -> &'static str {
    tokio::time::sleep(Duration::from_millis(ms)).await;
    "ran"
}

async fn gate(mut cancel: watch::Receiver<bool>, ms: u64) -> Option<&'static str> {
    let cancelled = async {
        if cancel.wait_for(|c| *c).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    tokio::select! {
        r = script(ms) => Some(r),
        _ = cancelled => None,
    }
}

#[tokio::main]
async fn main() {
    let (tx, mut rx) = broadcast::channel::<()>(4);
    println!("{:?}", cancellable(&mut rx, "a".into(), slow(4, 5)).await);
    println!("{:?}", cancellable(&mut rx, "b".into(), async { 1u8 }).await);
    let later = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(60)).await;
        let _ = tx.send(());
        tx
    });
    println!("{:?}", cancellable(&mut rx, "c".into(), slow(4, 2000)).await);
    let _tx = later.await.unwrap();
    println!("dropped {}", DROPPED.load(Ordering::SeqCst));

    println!("{:?}", guarded(&mut Some(&mut rx), tokio::time::sleep(Duration::from_millis(5))).await);
    println!("{:?}", guarded(&mut None, slow(8, 1)).await);

    println!("{:?} {:?}", rounds(slow(1, 60)).await, rounds(slow(1, 2000)).await);
    println!("{:?}", tagged("t", slow(5, 1)).await);

    let two = Twice(Inner);
    let all: Vec<&dyn Backend> = vec![&two];
    for backend in &all {
        println!("{:?} {:?}", backend.ask(3).await, backend.ask(10).await);
    }
    let first = all.first().ok_or("none").unwrap();
    println!("{:?} {:?}", first.ask(4).await, two.direct(4).await);

    let mut steer = Vec::new();
    println!("{} {steer:?}", { let n = retries(&mut steer, &mut rx).await; n });

    let mut end = Some(Box::pin(tokio::time::sleep(Duration::from_millis(5))));
    wait_end(&mut end).await;

    let (send, recv) = mpsc::channel(4);
    // Longer than `quiet` in all; a busy machine may stretch one of the sleeps a lot.
    let work = tokio::spawn(pump(recv, Duration::from_millis(1000)));
    for n in 1..13 {
        send.send(n).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    println!("{:?}", work.await.unwrap());
    drop(send);

    let (cancel, seen) = watch::channel(false);
    println!("{:?}", gate(seen.clone(), 5).await);
    cancel.send(true).unwrap();
    println!("{:?}", gate(seen, 2000).await);

    let mut count = 0;
    let one = async {
        count += 1;
        count
    };
    println!("{}", one.await);
    let (tell, told) = oneshot::channel();
    tell.send(7).unwrap();
    println!("{:?} {count}", told.await);
}
