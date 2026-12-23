fn main() {
    let mut n = 0;
    let r = loop {
        n += 3;
        if n > 10 {
            break n * 2;
        }
    };
    println!("{}", r);
    let mut found = None;
    'outer: for i in 1..10 {
        for j in 1..10 {
            if i * j == 42 {
                found = Some((i, j));
                break 'outer;
            }
            if j > i {
                continue 'outer;
            }
        }
    }
    println!("{:?}", found);
    let v = if n > 5 { "big" } else { "small" };
    println!("{}", v);
    let mut i = 10;
    while i > 0 {
        i -= 3;
    }
    println!("{}", i);
    for k in (0..10).rev().step_by(4) {
        println!("{} ", k);
    }
    for k in (1..=3).rev() {
        println!("{} ", k);
    }
    let mut s = 0u8;
    for x in 250..=255u8 {
        s = s.wrapping_add(x);
    }
    println!("{}", s);
    let mut it = 0..3;
    while let Some(x) = it.next() {
        println!("{}", x);
    }
    let mut stack = vec![1, 2, 3];
    while let Some(top) = stack.pop() {
        println!("{}", top);
    }
    let mut empty: std::ops::Range<i32> = 5..2;
    println!("{}", empty.count());
}
