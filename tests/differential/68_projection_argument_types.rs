// A parameter, return, or `let` type naming a projection is normalized
// once earlier arguments decide its self type.
fn total<I: Iterator<Item = i32>>(it: I, extra: Option<I::Item>) -> i32 {
    it.sum::<i32>() + extra.unwrap_or(0)
}

fn prepend<I: Iterator>(it: I, first: I::Item) -> Vec<I::Item> {
    let mut v = vec![first];
    for x in it {
        v.push(x);
    }
    v
}

fn head<I: Iterator>(mut it: I) -> Option<I::Item> {
    let x: Option<I::Item> = it.next();
    x
}

fn split<I: IntoIterator>(a: I, b: I::Item) -> (Vec<I::Item>, I::Item) {
    let mut v = Vec::new();
    for x in a {
        v.push(x);
    }
    (v, b)
}

struct Acc {
    base: i32,
}

impl Acc {
    fn add<I: Iterator<Item = i32>>(&self, it: I, last: Option<I::Item>) -> i32 {
        self.base + it.sum::<i32>() + last.unwrap_or(0)
    }
}

fn main() {
    let v = vec![1, 2, 3];
    println!("{}", total(v.into_iter(), Some(1)));
    println!("{}", total([5].into_iter(), None));
    println!("{:?}", prepend(vec![2, 3].into_iter(), 1));
    println!("{:?}", prepend("bc".chars(), 'a'));
    let r: Option<i32> = head(vec![7, 8].into_iter());
    println!("{:?} {}", r, head([7, 8].into_iter()) == Some(7));
    let s: Option<&str> = head(["x", "y"].into_iter());
    println!("{:?}", s);
    let (items, last) = split(vec![String::from("a")], String::from("b"));
    println!("{:?} {}", items, last);
    let acc = Acc { base: 10 };
    println!("{}", acc.add(vec![1, 2].into_iter(), Some(3)));
}
