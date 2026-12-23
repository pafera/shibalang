// `Box<dyn Iterator<Item = T>>` returned from a function, iterated
// with `for`, driven through adapters and held in a `Vec`.
struct Countdown {
    n: u32,
}

impl Iterator for Countdown {
    type Item = u32;
    fn next(&mut self) -> Option<u32> {
        if self.n == 0 {
            return None;
        }
        self.n -= 1;
        Some(self.n)
    }
}

fn evens(n: u32) -> Box<dyn Iterator<Item = u32>> {
    Box::new((0..n).filter(|x| x % 2 == 0))
}

fn pick(down: bool) -> Box<dyn Iterator<Item = u32>> {
    if down {
        Box::new(Countdown { n: 4 })
    } else {
        Box::new(10..13)
    }
}

fn words(text: &str) -> Box<dyn Iterator<Item = String>> {
    let v: Vec<String> = text.split(' ').map(|w| w.to_uppercase()).collect();
    Box::new(v.into_iter())
}

fn main() {
    for x in evens(7) {
        println!("even {}", x);
    }
    let total: u32 = evens(10).map(|x| x * 10).sum();
    println!("total {}", total);
    let mut it = pick(true);
    println!("{:?} {:?}", it.next(), it.next());
    let rest: Vec<u32> = it.collect();
    println!("{:?}", rest);
    println!("{}", pick(false).count());
    let mut all: Vec<Box<dyn Iterator<Item = u32>>> = Vec::new();
    all.push(evens(5));
    all.push(pick(true));
    all.push(Box::new(Countdown { n: 2 }));
    for (i, iter) in all.into_iter().enumerate() {
        let v: Vec<u32> = iter.collect();
        println!("{} {:?}", i, v);
    }
    for w in words("a bb ccc") {
        println!("{}", w);
    }
    let longest = words("x yyy zz").map(|w| w.len()).max();
    println!("{:?}", longest);
}
