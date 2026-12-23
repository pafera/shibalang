fn main() {
    let v: Vec<i32> = (1..=10).collect();
    println!("{:?}", v.iter().filter(|x| **x % 2 == 0).map(|x| x * x).collect::<Vec<_>>());
    println!("{}", v.iter().sum::<i32>());
    println!("{}", v.iter().product::<i32>());
    println!("{:?}", v.iter().rev().take(3).collect::<Vec<_>>());
    println!("{:?}", v.iter().skip(7).collect::<Vec<_>>());
    println!("{:?}", v.iter().step_by(3).collect::<Vec<_>>());
    println!("{:?}", v.iter().zip(v.iter().skip(1)).map(|(a, b)| a * b).collect::<Vec<_>>());
    println!("{:?}", v.iter().enumerate().filter(|(i, _)| i % 4 == 0).map(|(_, x)| *x).collect::<Vec<_>>());
    println!("{:?}", v.iter().position(|&x| x == 5));
    println!("{:?}", v.iter().max());
    println!("{:?}", v.iter().min_by_key(|x| (**x - 6).abs()));
    println!("{}", v.iter().any(|&x| x > 9));
    println!("{}", v.iter().all(|&x| x > 1));
    println!("{:?}", v.iter().fold(0, |a, x| a * 2 + x));
    println!("{:?}", v.chunks(4).map(|c| c.len()).collect::<Vec<_>>());
    println!("{:?}", v.windows(3).map(|w| w.iter().sum::<i32>()).collect::<Vec<_>>());
    println!("{:?}", v.iter().take_while(|x| **x < 4).collect::<Vec<_>>());
    println!("{:?}", v.iter().skip_while(|x| **x < 8).collect::<Vec<_>>());
    println!("{:?}", vec![vec![1, 2], vec![3], vec![]].into_iter().flatten().collect::<Vec<i32>>());
    println!("{:?}", (1..4).flat_map(|x| (0..x).map(move |y| x * 10 + y)).collect::<Vec<_>>());
    println!("{:?}", v.iter().copied().partition::<Vec<i32>, _>(|x| x % 3 == 0));
    println!("{:?}", "a,b,,c".split(',').collect::<Vec<_>>());
    println!("{:?}", v.iter().last());
    println!("{}", v.iter().count());
    println!("{:?}", (0..5).chain(10..12).collect::<Vec<_>>());
    println!("{:?}", v.iter().map(|x| x.to_string()).collect::<Vec<_>>().join("-"));
    let mut it = v.iter().peekable();
    let mut groups = Vec::new();
    while let Some(x) = it.next() {
        if let Some(n) = it.peek() {
            groups.push(*x + **n);
        }
    }
    println!("{:?}", groups);
    println!("{:?}", v.iter().scan(0, |s, x| { *s += *x; Some(*s) }).collect::<Vec<_>>());
    let r: Result<Vec<i32>, _> = "1 2 x".split(' ').map(|s| s.parse::<i32>()).collect();
    println!("{}", r.is_err());
    let o: Option<Vec<i32>> = vec![Some(1), Some(2)].into_iter().collect();
    println!("{:?}", o);
}
