struct D(i32);
impl Drop for D {
    fn drop(&mut self) {
        println!("drop {}", self.0);
    }
}
fn consume(d: D) {
    println!("consume {}", d.0);
}
fn pass(d: D) -> D {
    d
}
fn main() {
    let mut v = Vec::new();
    v.push(D(1));
    v.push(D(2));
    v.push(D(3));
    for d in v {
        if d.0 == 2 {
            println!("skip");
            continue;
        }
        println!("visit {}", d.0);
    }
    println!("loop done");
    let mut w = Vec::new();
    w.push(D(10));
    w.push(D(11));
    w.push(D(12));
    for d in w {
        if d.0 == 11 {
            break;
        }
    }
    println!("break done");
    consume(D(20));
    println!("after consume");
    let p = pass(D(30));
    println!("passed {}", p.0);
    let mut u = Vec::new();
    u.push(D(40));
    u.push(D(41));
    let mut it = u.into_iter();
    let first = it.next();
    println!("got {}", first.as_ref().unwrap().0);
    drop(it);
    println!("iterator dropped");
    let mut v2 = Vec::new();
    v2.push(D(50));
    v2.push(D(51));
    v2.push(D(52));
    v2.remove(1);
    println!("removed");
    v2.truncate(1);
    println!("truncated");
    v2.insert(0, D(53));
    let s = v2.swap_remove(0);
    println!("swap removed {}", s.0);
    let o: Option<D> = Some(D(60));
    let m = o.map(|d| D(d.0 + 1));
    println!("mapped {}", m.as_ref().unwrap().0);
    println!("end");
}
