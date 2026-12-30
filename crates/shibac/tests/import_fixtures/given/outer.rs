use futures::stream::BoxStream;
use futures::{stream, Stream, StreamExt, TryStreamExt};

#[derive(Clone, Copy, Debug)]
struct Pair {
    a: i64,
    b: i64,
}

impl Pair {
    fn bump(&mut self) -> i64 {
        self.a += 1;
        self.a
    }
    async fn own(mut self) -> i64 {
        let v: Vec<i64> = stream::iter(1..4).then(|x| async move { self.a += x; self.a }).collect().await;
        println!("{v:?}");
        self.a
    }
}

struct Count {
    n: i64,
}

impl Count {
    async fn all(&mut self) -> i64 {
        stream::iter(1..4)
            .for_each(|x| {
                self.n += x;
                let n = self.n;
                async move { println!("count {n}") }
            })
            .await;
        self.n
    }
}

async fn work(x: i64) -> i64 {
    println!("work {x}");
    x + 1
}

struct Rows {
    all: Vec<i64>,
}

impl Rows {
    fn read<'a>(&'a self) -> impl Stream<Item = i64> + 'a {
        stream::iter(0..3).then(|x| { let m = self.all[x]; async move { m + 1 } })
    }
}

fn read<'a>(r: &'a Vec<i64>) -> impl Stream<Item = i64> + 'a {
    stream::iter(1..4).then(|x| { let m = r[0]; async move { m + x } })
}

fn boxed<'a>(r: &'a [i64]) -> BoxStream<'a, i64> {
    let s = &r[1..];
    stream::iter(0..2).then(|x| { let m = r[0] + s[x]; async move { println!("{m}"); m } }).boxed()
}

async fn add(a: i64, b: i64) -> i64 {
    a + b
}

struct Loud(&'static str);

impl Drop for Loud {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}

#[tokio::main]
async fn main() {
    println!("integer");
    let mut t = 0;
    stream::iter(1..4).for_each(|x| { t += x; async move { println!("{x}"); } }).await;
    println!("{t}");
    let mut t = 0;
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += x; async move { work(x).await } }).collect().await;
    println!("{v:?} {t}");
    let mut t = 0;
    let v: Vec<i64> = stream::iter(1..4).filter_map(|x| { t += x; async move { if x > 1 { Some(x) } else { None } } }).collect().await;
    println!("{v:?} {t}");
    println!("read after the change");
    let mut t = 0;
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += x; async move { t * 10 } }).collect().await;
    println!("{v:?} {t}");
    println!("changed in the block");
    let mut t = 5;
    let v: Vec<i64> = stream::iter(1..4).then(|x| async move { t += x; t }).collect().await;
    println!("{v:?} {t}");
    let mut t = 5;
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += 1; async move { t += x; t } }).collect().await;
    println!("{v:?} {t}");
    println!("copy");
    let mut p = Pair { a: 0, b: 1 };
    let v: Vec<i64> = stream::iter(1..4).then(|x| { p.a += x; async move { p.a + p.b } }).collect().await;
    println!("{v:?} {p:?}");
    let v: Vec<i64> = stream::iter(1..4).then(|x| async move { p.bump() + x }).collect().await;
    println!("{v:?} {p:?}");
    let v: Vec<i64> = stream::iter(1..4).then(|x| { p.b += x; async move { p.bump() } }).collect().await;
    println!("{v:?} {p:?}");
    println!("reference");
    let mut t = 0;
    let r = &mut t;
    stream::iter(1..4).for_each(|x| { *r += x; async move { println!("{x}"); } }).await;
    *r += 100;
    println!("{t}");
    println!("vec");
    let mut all = Vec::new();
    stream::iter(1..4).for_each(|x| { all.push(x); let n = all.len(); async move { println!("{n}"); } }).await;
    println!("{all:?}");
    println!("fold");
    let mut calls = 0;
    let sum = stream::iter(1..4).fold(0, |a, x| { calls += 1; async move { a + x } }).await;
    println!("{sum} {calls}");
    println!("filter, take_while, try_for_each");
    let mut calls = 0;
    let n = stream::iter(1..4).filter(|x| { calls += 1; let x = *x; async move { x != 2 } }).count().await;
    let m = stream::iter(1..4).take_while(|x| { calls += 1; let x = *x; async move { x < 2 } }).count().await;
    println!("{n} {m} {calls}");
    let mut t = 0;
    let r: Result<(), String> = stream::iter([Ok(1), Ok(2)]).try_for_each(|x| { t += x; async move { Ok(()) } }).await;
    println!("{r:?} {t}");
    println!("unfold");
    let mut calls = 0;
    let v: Vec<i64> = stream::unfold(0, |x| { calls += 1; async move { if x < 3 { Some((x, x + 1)) } else { None } } }).collect().await;
    println!("{v:?} {calls}");
    println!("nested");
    let mut t = 0;
    let mut inner = 0;
    stream::iter(1..3).for_each(|x| {
        t += x;
        let mut own = 0;
        async move {
            stream::iter(0..2).for_each(|y| { own += y + x; inner += 1; async move { println!("{y}"); } }).await;
            println!("own {own} inner {inner}");
        }
    }).await;
    println!("{t} {inner}");
    println!("method");
    println!("{}", Count { n: 1 }.all().await);
    println!("spawn");
    let mut t = 0;
    let task = tokio::spawn(async move { t += 1; t });
    println!("{} {t}", task.await.unwrap());
    let mut t = 1;
    let mut joins = Vec::new();
    for _ in 0..2 { t += 1; joins.push(tokio::spawn(async move { t += 1; t })); }
    for join in joins { println!("{}", join.await.unwrap()); }
    println!("{t}");
    println!("move that is written");
    let mut t = 0;
    let v: Vec<i64> = stream::iter(1..4).then(move |x| { t += x; async move { t } }).collect().await;
    println!("{v:?} {t}");
    let mut t = 0;
    let v: Vec<i64> = stream::iter(1..4).then(move |x| async move { t += x; t }).collect().await;
    println!("{v:?} {t}");
    println!("cell");
    let cell = tokio::sync::OnceCell::new();
    let mut t = 0;
    let loud = Loud("cell");
    println!("{}", cell.get_or_init(|| { t += 1; async move { println!("in {}", loud.0); work(1).await } }).await);
    println!("after {t}");
    let cell = tokio::sync::OnceCell::new();
    let loud = Loud("moved");
    let mut t = 0;
    println!("{}", cell.get_or_init(|| { t += 1; async move { let _own = &loud; work(2).await } }).await);
    println!("after {t}");
    println!("errors");
    let mut t = 0;
    let r: Result<(), String> = stream::iter([Ok(1), Ok(2), Ok(3)]).try_for_each(|x: i64| { t += 1; async move { t += x; let n: i64 = "7".parse::<i64>().map_err(|e| e.to_string())?; if t + n > 11 { return Err(format!("at {t}")); } Ok(()) } }).await;
    println!("{r:?} {t}");
    println!("lent to the outside");
    let text = String::from("a");
    let v: Vec<String> = stream::iter(1..3).then(|x| { let text = text.clone(); async move { format!("{text}{x}") } }).collect().await;
    println!("{v:?} {text}");
    println!("kept");
    let mut t = 0;
    let mut k = |x: i64| { t += x; async move { t } };
    println!("{} {}", k(1).await, k(2).await);
    println!("{t}");
    let mut t = 0;
    let k = |x: i64| { t += x; async move { work(x).await } };
    println!("{:?}", stream::iter(0..3).then(k).collect::<Vec<_>>().await);
    println!("{t}");
    println!("buffered");
    let mut t = 0;
    let v: Vec<i64> = stream::iter(1..4).map(|x| { t += x; async move { t } }).buffered(1).collect().await;
    println!("{v:?} {t}");
    println!("closure that counts");
    let mut n = 0i64;
    let mut c = move || { n += 1; n };
    c();
    let mut t = 0;
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += x; async move { c() } }).collect().await;
    println!("{v:?} {t} {}", c());
    let v: Vec<i64> = stream::iter(1..4).then(|x| async move { c() + x }).collect().await;
    println!("{v:?} {}", c());
    println!("patterns");
    let mut p = (1i64, 2i64);
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += x; async move { let (ref mut a, b) = p; *a += x; *a + b + p.0 } }).collect().await;
    println!("{v:?} {p:?}");
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += x; async move { match p { (ref mut a, _) => *a += x } p.0 } }).collect().await;
    println!("{v:?} {p:?}");
    let mut o = Some(1i64);
    let v: Vec<Option<i64>> = stream::iter(1..4).then(|x| { t += x; async move { if let Some(ref mut a) = o { *a += x; } o } }).collect().await;
    println!("{v:?} {o:?}");
    let mut k = 1i64;
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += x; async move { let _y; (k, _y) = (k + x, 1); k } }).collect().await;
    println!("{v:?} {k}");
    let mut q = [1i64, 2];
    let v: Vec<i64> = stream::iter(1..4).then(|x| { t += x; async move { for one in q.iter_mut() { *one += x; } let r = &mut q; r[0] += 1; q[0] + q[1] } }).collect().await;
    println!("{v:?} {q:?}");
    println!("only read");
    let mut w = Pair { a: 1, b: 2 };
    let v: Vec<i64> = stream::iter(1..4).then(|x| { w.b += x; async move { let y = w.a; assert!(w.b > 0); add(w.a, w.b).await + y } }).collect().await;
    println!("{v:?} {w:?} {}", w.bump());
    println!("{} {w:?}", w.own().await);
    println!("references");
    let all = vec![5, 6, 7];
    println!("{:?}", read(&all).collect::<Vec<_>>().await);
    println!("{:?}", boxed(&all).collect::<Vec<_>>().await);
    let r = &all;
    let v: Vec<i64> = stream::iter(0..3).then(|x| { let m = r[x]; async move { c() + m } }).collect().await;
    println!("{v:?} {}", c());
    println!("{:?}", Rows { all }.read().collect::<Vec<_>>().await);
    println!("{t}");
    q[0] = 0; o = None; k = 0; p.0 = 0;
    println!("{q:?} {o:?} {k} {p:?}");
    println!("a name that is used again");
    let list = [1i64, 2];
    let mut n = 0i64;
    let v: Vec<i64> = stream::iter(1..4).then(|x| { let k: i64 = list.iter().map(|n| n * 2).sum(); async move { n += k + x; n } }).collect().await;
    println!("{v:?} {n}");
    let v: Vec<i64> = stream::iter(1..4).then(|x| { { let n = 5; t += n; } async move { n += x; n } }).collect().await;
    println!("{v:?} {n}");
    let v: Vec<i64> = stream::iter(1..4).then(|x| { let mut n = x * 2; async move { n += x; n } }).collect().await;
    println!("{v:?} {n}");
    n += 1;
    println!("{n}");
}
