fn sum(s: &[i64]) -> i64 {
    s.iter().sum()
}
fn main() {
    let mut a = [5, 3, 8, 1, 9, 2];
    println!("{}", sum(&[1, 2, 3]));
    println!("{:?}", &a[1..4]);
    println!("{:?}", &a[..2]);
    println!("{:?}", &a[4..]);
    println!("{:?}", &a[..=2]);
    a.sort();
    println!("{:?}", a);
    a.reverse();
    println!("{:?}", a);
    let (l, r) = a.split_at(2);
    println!("{:?} {:?}", l, r);
    println!("{:?} {:?} {:?}", a.first(), a.last(), a.get(10));
    println!("{}", a.contains(&8));
    a[1..5].reverse();
    println!("{:?}", a);
    a.swap(0, 5);
    println!("{:?}", a);
    let mut v = vec![3, 1, 2];
    v.extend_from_slice(&[9, 8]);
    v.insert(1, 7);
    v.remove(0);
    v.truncate(4);
    println!("{:?}", v);
    v.sort_by(|x, y| y.cmp(x));
    println!("{:?}", v);
    v.dedup();
    v.retain(|x| *x != 7);
    println!("{:?}", v);
    match &v[..] {
        [first, .., last] => println!("{} {}", first, last),
        _ => println!("short"),
    }
    match &v[..] {
        [x, rest @ ..] => println!("{} {:?}", x, rest),
        [] => println!("empty"),
    }
    println!("{:?}", v.iter().rev().collect::<Vec<_>>());
    println!("{}", v.is_empty());
    let mut m = [[0u8; 3]; 2];
    m[1][2] = 7;
    println!("{:?}", m);
    let mut w = vec![1, 2, 3, 4, 5];
    let d: Vec<i32> = w.drain(1..3).collect();
    println!("{:?} {:?}", d, w);
    w.rotate_left(1);
    println!("{:?}", w);
}
