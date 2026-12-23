use std::sync::mpsc::channel;
use std::thread;

fn sum_range(lo: i64, hi: i64) -> i64 {
    let mut sum: i64 = 0;
    let mut i = lo;
    while i <= hi {
        sum += (i * i) % 7;
        i += 1;
    }
    sum
}

fn main() {
    let n: i64 = 2800000000;
    let workers: i64 = 4;
    let (tx, rx) = channel::<i64>();
    let mut handles: Vec<thread::JoinHandle<i64>> = Vec::new();
    for k in 0..workers {
        let lo = (n * k) / workers + 1;
        let hi = (n * (k + 1)) / workers;
        let sender = tx.clone();
        handles.push(thread::spawn(move || {
            let part = sum_range(lo, hi);
            sender.send(part).unwrap();
            part
        }));
    }
    let mut total: i64 = 0;
    for _ in 0..workers {
        total += rx.recv().unwrap();
    }
    let mut joined: i64 = 0;
    for handle in handles {
        joined += handle.join().unwrap();
    }
    println!("total {} joined {}", total, joined);
}
