use std::io::SeekFrom;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter};
use tokio::process::Command;
use tokio::sync::{Barrier, OnceCell, RwLock};
use tokio_stream::wrappers::{
    BroadcastStream, IntervalStream, ReceiverStream, UnboundedReceiverStream,
};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

tokio::task_local! {
    static REQUEST: String;
    pub static DEPTH: u32;
}

static CELL: OnceCell<String> = OnceCell::const_new();

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

async fn make(n: u32) -> String {
    tokio::time::sleep(ms(2)).await;
    format!("made {n}")
}

async fn files(root: &Path) -> std::io::Result<()> {
    let _ = tokio::fs::remove_dir_all(root).await;
    println!("missing: {}", tokio::fs::try_exists(root).await?);
    tokio::fs::create_dir_all(root.join("a/b")).await?;
    let one = root.join("one.txt");
    tokio::fs::write(&one, b"first line\nsecond\n").await?;
    let mut file = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&one)
        .await?;
    file.write_all(b"third\n").await?;
    file.flush().await?;
    file.sync_all().await?;
    drop(file);
    println!("{:?}", tokio::fs::read_to_string(&one).await?);
    println!("len {}", tokio::fs::metadata(&one).await?.len());
    tokio::fs::copy(&one, root.join("two.txt")).await?;
    tokio::fs::hard_link(&one, root.join("a/link")).await?;
    tokio::fs::rename(root.join("two.txt"), root.join("a/two.txt")).await?;
    match tokio::fs::read(root.join("two.txt")).await {
        Ok(_) => println!("still there"),
        Err(e) => println!("{:?}: {e}", e.kind()),
    }
    let mut names = Vec::new();
    let mut entries = tokio::fs::read_dir(root.join("a")).await?;
    while let Some(entry) = entries.next_entry().await? {
        let kind = entry.file_type().await?;
        let size = if kind.is_file() {
            entry.metadata().await?.len()
        } else {
            0
        };
        names.push((
            entry.file_name().to_string_lossy().into_owned(),
            kind.is_dir(),
            size,
        ));
    }
    names.sort();
    println!("{names:?}");
    let mut count = 0;
    if let Ok(mut dir) = tokio::fs::read_dir(root).await {
        while let Ok(Some(entry)) = dir.next_entry().await {
            count += entry.path().components().count() - root.components().count();
        }
    }
    println!("{count} entries");
    let mut file = tokio::fs::File::create(root.join("data")).await?;
    file.write_all(&[7u8; 100]).await?;
    file.write_u32(0x01020304).await?;
    file.write_u16_le(0x0506).await?;
    file.set_len(104).await?;
    println!("size {}", file.metadata().await?.len());
    drop(file);
    let mut file = tokio::fs::File::open(root.join("data")).await?;
    println!("at {}", file.seek(SeekFrom::Start(99)).await?);
    let mut five = [0u8; 5];
    file.read_exact(&mut five).await?;
    println!("{five:?} {}", file.stream_position().await?);
    println!("{:?}", file.read_u8().await.map_err(|e| e.kind()));
    file.rewind().await?;
    let mut rest = Vec::new();
    println!("read {}", file.read_to_end(&mut rest).await?);
    let lines = BufReader::new(tokio::fs::File::open(&one).await?);
    let mut lines = lines.lines();
    while let Some(line) = lines.next_line().await? {
        println!("line {line}");
    }
    let mut out = BufWriter::new(tokio::fs::File::create(root.join("out")).await?);
    for n in 0..1000u32 {
        out.write_all(n.to_string().as_bytes()).await?;
    }
    out.flush().await?;
    println!("out {}", tokio::fs::metadata(root.join("out")).await?.len());
    tokio::fs::symlink(&one, root.join("sym")).await?;
    println!(
        "sym {}",
        tokio::fs::symlink_metadata(root.join("sym"))
            .await?
            .file_type()
            .is_symlink()
    );
    tokio::fs::remove_file(&one).await?;
    println!(
        "{:?}",
        tokio::fs::remove_file(&one)
            .await
            .map_err(|e| e.to_string())
    );
    println!("{:?}", tokio::fs::remove_dir(root.join("a")).await.is_err());
    tokio::fs::remove_dir_all(root).await
}

async fn processes() -> std::io::Result<()> {
    let out = Command::new("sh")
        .args(["-c", "echo $A; echo err >&2; exit 3"])
        .env("A", "hi")
        .output()
        .await?;
    println!(
        "{:?} {:?} {:?}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
        out.status.code()
    );
    println!("{}", Command::new("true").status().await?);
    println!(
        "{:?}",
        Command::new("/no/such/thing")
            .output()
            .await
            .map_err(|e| e.kind())
    );
    let mut child = Command::new("cat")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let mut stdin = child.stdin.take().unwrap();
    let stdout = child.stdout.take().unwrap();
    let writer = tokio::spawn(async move {
        for n in 0..3 {
            stdin
                .write_all(format!("line {n}\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let mut lines = BufReader::new(stdout).lines();
    while let Some(line) = lines.next_line().await? {
        println!("cat: {line}");
    }
    writer.await.unwrap();
    println!("{}", child.wait().await?);
    let mut child = Command::new("sleep").arg("30").kill_on_drop(true).spawn()?;
    println!(
        "running {}",
        child.id().is_some() && child.try_wait()?.is_none()
    );
    println!(
        "timed out {}",
        tokio::time::timeout(ms(20), child.wait()).await.is_err()
    );
    child.start_kill()?;
    println!("{}", child.wait().await?);
    let child = Command::new("sh")
        .arg("-c")
        .arg("echo out")
        .stdout(Stdio::piped())
        .spawn()?;
    println!("{:?}", child.wait_with_output().await?.stdout);
    let slow = tokio::time::timeout(
        ms(20),
        Command::new("sleep").arg("30").kill_on_drop(true).output(),
    )
    .await;
    println!("slow {}", slow.is_err());
    Ok(())
}

async fn locks() {
    let lock = Arc::new(RwLock::new(1));
    {
        let a = lock.read().await;
        let b = lock.read().await;
        println!("{} {}", *a + *b, lock.try_write().is_err());
    }
    let mut tasks = Vec::new();
    for n in 0..10 {
        let lock = lock.clone();
        tasks.push(tokio::spawn(async move {
            *lock.write().await += n;
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    println!("{}", *lock.read().await);
    let owned = lock.clone().write_owned().await;
    println!("{}", lock.try_read().is_err());
    drop(owned);
    println!("{}", Arc::try_unwrap(lock).unwrap().into_inner());
    println!(
        "{} {}",
        CELL.initialized(),
        CELL.get_or_init(|| make(1)).await
    );
    println!(
        "{}",
        CELL.get_or_init(|| async { "other".to_string() }).await
    );
    let cell: OnceCell<u32> = OnceCell::new();
    println!(
        "{:?}",
        cell.get_or_try_init(|| async { "x".parse::<u32>() })
            .await
            .is_err()
    );
    println!(
        "{:?}",
        cell.get_or_try_init(|| async { "5".parse::<u32>() }).await
    );
    println!("{:?} {:?}", cell.set(6), cell.get());
    let barrier = Arc::new(Barrier::new(3));
    let mut tasks = Vec::new();
    for _ in 0..3 {
        let barrier = barrier.clone();
        tasks.push(tokio::spawn(
            async move { barrier.wait().await.is_leader() },
        ));
    }
    let mut leaders = 0;
    for task in tasks {
        leaders += u32::from(task.await.unwrap());
    }
    println!("leaders {leaders}");
}

struct Server {
    cancel: CancellationToken,
    tracker: TaskTracker,
}

impl Server {
    fn start(&self, n: u64) {
        let cancel = self.cancel.child_token();
        self.tracker.spawn(async move {
            let mut ticks = 0u64;
            loop {
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(ms(n)) => ticks += 1,
                }
            }
            if ticks == 0 {
                println!("no tick");
            }
        });
    }
}

async fn tokens() {
    let server = Server {
        cancel: CancellationToken::new(),
        tracker: TaskTracker::new(),
    };
    for n in 1..4 {
        server.start(n);
    }
    server
        .tracker
        .spawn(server.cancel.clone().cancelled_owned());
    tokio::time::sleep(ms(30)).await;
    println!("{} {:?}", server.tracker.len(), server.cancel);
    server.tracker.close();
    server.cancel.cancel();
    server.tracker.wait().await;
    println!("{} {:?}", server.tracker.len(), server.cancel);
    let token = CancellationToken::new();
    println!("{:?}", token.run_until_cancelled(make(2)).await);
    let (tx, mut rx) = tokio::sync::mpsc::channel::<u32>(1);
    let guard = token.clone().drop_guard();
    tokio::spawn(async move {
        tokio::time::sleep(ms(10)).await;
        drop(guard);
    });
    println!("{:?}", token.run_until_cancelled(rx.recv()).await);
    drop(tx);
    println!("{}", token.is_cancelled());
}

async fn streams() {
    use tokio_stream::StreamExt;
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    tokio::spawn(async move {
        for n in 0..5 {
            tx.send(n).await.unwrap();
        }
    });
    let mut stream = ReceiverStream::new(rx).map(|n| n * 2).filter(|n| *n != 4);
    while let Some(n) = stream.next().await {
        print!("{n} ");
    }
    println!();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tx.send(1).unwrap();
    drop(tx);
    let all: Vec<i32> = UnboundedReceiverStream::new(rx)
        .chain(tokio_stream::iter(vec![2, 3]))
        .chain(tokio_stream::once(4))
        .collect()
        .await;
    println!("{all:?}");
    let (tx, rx) = tokio::sync::broadcast::channel(2);
    for n in 0..4 {
        tx.send(n).unwrap();
    }
    drop(tx);
    let all: Vec<_> = BroadcastStream::new(rx).collect().await;
    println!("{all:?}");
    let ticks = IntervalStream::new(tokio::time::interval(ms(2)))
        .take(3)
        .fold(0, |n, _| n + 1)
        .await;
    println!("{ticks}");
    let merged: Vec<i32> = tokio_stream::iter(vec![1, 2])
        .merge(tokio_stream::iter(vec![10, 20, 30]))
        .collect()
        .await;
    println!("{merged:?}");
    let slow = tokio_stream::iter(vec![1u64, 40, 2])
        .then(|n| async move {
            tokio::time::sleep(ms(n * 50)).await;
            n
        })
        .timeout(ms(500));
    let slow: Vec<Option<u64>> = slow.map(|item| item.ok()).collect().await;
    println!("{slow:?}");
    let parts: Vec<Vec<i32>> = tokio_stream::iter(0..5)
        .chunks_timeout(2, ms(50))
        .collect()
        .await;
    println!("{parts:?}");
    let reader = tokio_util::io::ReaderStream::with_capacity(&b"hello world"[..], 4);
    let parts: Vec<_> = reader.map(|part| part.unwrap()).collect().await;
    println!("{parts:?}");
    let parts = tokio_stream::iter(vec![
        Ok::<_, std::io::Error>(bytes::Bytes::from("ab\nc")),
        Ok(bytes::Bytes::from("d")),
    ]);
    let mut reader = tokio_util::io::StreamReader::new(parts);
    let mut text = String::new();
    println!("{} {text:?}", reader.read_line(&mut text).await.unwrap());
    println!(
        "{} {text:?}",
        reader.read_to_string(&mut text).await.unwrap()
    );
}

async fn show(what: &str) {
    println!(
        "{what} {:?} {:?}",
        REQUEST.try_with(|r| r.clone()).ok(),
        DEPTH.try_with(|d| *d).ok()
    );
}

async fn task_locals() {
    show("out").await;
    REQUEST
        .scope("r1".to_string(), async {
            show("in").await;
            DEPTH.scope(2, show("deep")).await;
            tokio::spawn(show("task")).await.unwrap();
            let id = REQUEST.with(|r| r.clone());
            tokio::spawn(REQUEST.scope(id, async { show("handed").await }))
                .await
                .unwrap();
        })
        .await;
    show("out").await;
}

async fn pipes() -> std::io::Result<()> {
    let (mut a, mut b) = tokio::io::duplex(8);
    let writer = tokio::spawn(async move { a.write_all(b"longer than eight").await });
    let mut text = String::new();
    b.read_to_string(&mut text).await?;
    writer.await.unwrap()?;
    println!("{text}");
    let (stream, mut far) = tokio::io::duplex(64);
    let (mut rd, mut wr) = tokio::io::split(stream);
    wr.write_all(b"ping").await?;
    let mut four = [0u8; 4];
    far.read_exact(&mut four).await?;
    far.write_all(b"pong").await?;
    rd.read_exact(&mut four).await?;
    println!("{}", String::from_utf8_lossy(&four));
    let mut sink = tokio::io::sink();
    println!("{}", tokio::io::copy(&mut &b"12345"[..], &mut sink).await?);
    let mut head = (&b"12345"[..]).take(3);
    let mut out = Vec::new();
    tokio::io::copy(&mut head, &mut out).await?;
    println!("{out:?}");
    let mut stdout = tokio::io::stdout();
    stdout.write_all(b"to stdout\n").await?;
    stdout.flush().await
}

async fn signals() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).unwrap();
        let id = std::process::id().to_string();
        Command::new("kill")
            .args(["-TERM", &id])
            .status()
            .await
            .unwrap();
        println!("term {:?}", term.recv().await);
        tokio::select! {
            _ = tokio::signal::ctrl_c() => println!("ctrl c"),
            _ = term.recv() => println!("again"),
            _ = tokio::time::sleep(ms(10)) => println!("no signal"),
        }
    }
}

#[tokio::main]
async fn main() {
    let root = std::env::temp_dir().join(format!("import-tokio-{}", std::process::id()));
    files(&root).await.unwrap();
    processes().await.unwrap();
    locks().await;
    tokens().await;
    streams().await;
    task_locals().await;
    pipes().await.unwrap();
    signals().await;
}
