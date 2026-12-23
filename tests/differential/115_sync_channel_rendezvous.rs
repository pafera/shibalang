use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{sync_channel, channel, RecvTimeoutError, TrySendError};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

struct Counted(Arc<AtomicUsize>);

impl Drop for Counted {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn main() {
    let (tx, rx) = sync_channel::<i32>(0);
    match tx.try_send(1) {
        Err(TrySendError::Full(v)) => println!("full {v}"),
        _ => println!("unexpected"),
    }
    // The sender only flags its return: a print would race main's.
    let sender = tx.clone();
    let sent = Arc::new(AtomicBool::new(false));
    let flag = sent.clone();
    let handle = thread::spawn(move || {
        sender.send(5).unwrap();
        flag.store(true, Ordering::SeqCst);
    });
    thread::sleep(Duration::from_millis(100));
    println!("before recv, send returned: {}", sent.load(Ordering::SeqCst));
    println!("got {}", rx.recv().unwrap());
    handle.join().unwrap();
    println!("after join, send returned: {}", sent.load(Ordering::SeqCst));
    let (tx2, rx2) = sync_channel::<i32>(0);
    let parked = thread::spawn(move || tx2.send(8).is_err());
    thread::sleep(Duration::from_millis(100));
    drop(rx2);
    println!("parked sender got its value back: {}", parked.join().unwrap());
    let (tx3, rx3) = channel::<i32>();
    println!("{:?}", rx3.recv_timeout(Duration::from_millis(10)) == Err(RecvTimeoutError::Timeout));
    drop(tx3);
    println!("{:?}", rx3.recv_timeout(Duration::from_millis(10)) == Err(RecvTimeoutError::Disconnected));
    let drops = Arc::new(AtomicUsize::new(0));
    let (tx4, rx4) = channel::<Counted>();
    for _ in 0..3 {
        tx4.send(Counted(drops.clone())).unwrap();
    }
    println!("before drop {}", drops.load(Ordering::SeqCst));
    drop(rx4);
    println!("after drop {}", drops.load(Ordering::SeqCst));
    let back = tx4.send(Counted(drops.clone()));
    println!("send failed {} drops {}", back.is_err(), drops.load(Ordering::SeqCst));
    drop(back);
    println!("drops {}", drops.load(Ordering::SeqCst));
    let _ = tx;
}
