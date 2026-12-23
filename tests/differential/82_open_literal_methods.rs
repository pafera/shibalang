// A trait method on an unsuffixed literal leaves its type open.
fn count(xs: &[i32]) -> usize {
    let mut n = 0;
    for _x in xs {
        n += 1;
    }
    let s = n.to_string();
    println!("{}", s);
    n
}

fn widest(a: u8) -> u8 {
    let n = 250;
    let m = n.max(a);
    let lo = n.min(7);
    let w: u64 = n.into();
    println!("{} {} {} {:?}", m, lo, w, n.cmp(&a));
    n
}

fn half() -> f32 {
    let x = 0.1;
    println!("{}", x.to_string());
    x
}

fn main() {
    let n = count(&[1, 2, 3]);
    let b = widest(9).wrapping_add(10);
    println!("{} {} {}", n, b, half() + 0.2);
    let d = 30;
    println!("{} {}", d.to_string(), d.max(1));
}
