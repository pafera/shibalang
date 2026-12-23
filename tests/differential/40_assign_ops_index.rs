fn idx(log: &mut Vec<i32>, i: usize) -> usize {
    log.push(i as i32);
    i
}
fn main() {
    let mut a = [1u8, 2, 3, 4];
    a[1] += 250;
    a[2] <<= 2;
    a[3] ^= 0xff;
    a[0] |= 0x10;
    a[0] &= 0x1f;
    println!("{:?}", a);
    let mut log = Vec::new();
    let mut v = vec![10, 20, 30];
    v[idx(&mut log, 1)] += 5;
    let k = idx(&mut log, 0);
    let t = v[k];
    v[idx(&mut log, 2)] -= t;
    println!("{:?} {:?}", v, log);
    let mut x = 100i32;
    x /= 7;
    x %= 5;
    x *= -3;
    x >>= 1;
    println!("{}", x);
    let mut f = 1.5f64;
    f *= 2.0;
    f -= 0.25;
    f /= 2.0;
    println!("{}", f);
    let mut s = String::from("a");
    s += "b";
    s += &String::from("c");
    println!("{}", s);
    let mut m = [[1, 2], [3, 4]];
    m[1][0] *= m[0][1];
    println!("{:?}", m);
    let mut t = (1u32, 2u32);
    t.0 <<= 31;
    t.1 = t.1.wrapping_sub(3);
    println!("{:?}", t);
    let mut b = true;
    b &= false;
    b |= true;
    b ^= true;
    println!("{}", b);
    let mut c = 5i64;
    c -= -c;
    println!("{}", c);
}
