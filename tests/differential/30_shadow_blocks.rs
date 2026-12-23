fn side(log: &mut Vec<&'static str>, name: &'static str, v: i32) -> i32 {
    log.push(name);
    v
}
fn main() {
    let x = 5;
    let x = x * 2;
    {
        let x = "inner";
        println!("{}", x);
    }
    println!("{}", x);
    let y = {
        let t = x + 1;
        t * t
    };
    println!("{}", y);
    let z = if y > 100 { "big" } else { "small" };
    println!("{}", z);
    let mut log = Vec::new();
    let r = side(&mut log, "a", 1) + side(&mut log, "b", 2) * side(&mut log, "c", 3);
    println!("{} {:?}", r, log);
    let mut log2 = Vec::new();
    let b = side(&mut log2, "p", 0) != 0 && side(&mut log2, "q", 1) != 0;
    let c = side(&mut log2, "r", 1) != 0 || side(&mut log2, "s", 1) != 0;
    println!("{} {} {:?}", b, c, log2);
    let mut arr = [0; 3];
    let mut i = 0;
    arr[i] = {
        i += 1;
        i * 10
    };
    println!("{:?} {}", arr, i);
    let mut a = 1;
    a += {
        a += 1;
        a
    };
    println!("{}", a);
    let t = (side(&mut log2, "t1", 1), side(&mut log2, "t2", 2));
    println!("{:?} {:?}", t, log2);
    let (mut p, mut q) = (1, 2);
    std::mem::swap(&mut p, &mut q);
    println!("{} {}", p, q);
    let u = ();
    println!("{:?}", u);
}
