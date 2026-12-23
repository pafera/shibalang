#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct P {
    age: u32,
    name: String,
}
fn main() {
    let mut v = vec![
        P { age: 30, name: "bob".into() },
        P { age: 25, name: "amy".into() },
        P { age: 30, name: "al".into() },
        P { age: 25, name: "zed".into() },
    ];
    v.sort();
    println!("{:?}", v.iter().map(|p| p.name.as_str()).collect::<Vec<_>>());
    v.sort_by(|a, b| b.age.cmp(&a.age).then(a.name.cmp(&b.name)));
    println!("{:?}", v.iter().map(|p| p.name.as_str()).collect::<Vec<_>>());
    v.sort_by_key(|p| p.name.len());
    println!("{:?}", v.iter().map(|p| p.name.as_str()).collect::<Vec<_>>());
    let mut f = vec![2.5, -1.0, 9.75, 0.0];
    f.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!("{:?}", f);
    let mut w = vec!["pear", "apple", "fig"];
    w.sort_unstable();
    println!("{:?}", w);
    w.sort_by(|a, b| b.len().cmp(&a.len()));
    println!("{:?}", w);
    let s = [1, 3, 5, 7, 9];
    println!("{:?} {:?}", s.binary_search(&7), s.binary_search(&4));
    println!("{:?}", s.iter().max_by_key(|x| (*x % 4, **x)));
    println!("{:?}", v.iter().min());
    println!("{:?}", "b".to_string().cmp(&"a".to_string()));
    println!("{:?}", (1, "z").cmp(&(1, "a")));
    println!("{:?}", [1, 2][..].cmp(&[1, 2, 0][..]));
    let mut big: Vec<u32> = (0..1000).map(|i| (i * 7919) % 1009).collect();
    big.sort();
    big.dedup();
    println!("{} {:?}", big.len(), &big[..5]);
}
