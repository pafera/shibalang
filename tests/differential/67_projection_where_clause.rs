// A where-clause may bound an associated-type projection
// (`I::Item: PartialEq + Debug`), on fns and impls, in either order.
use std::fmt::Debug;
use std::fmt::Display;

fn first_repeat<I: Iterator>(it: I) -> Option<I::Item>
where
    I::Item: PartialEq + Debug + Clone,
{
    let v: Vec<I::Item> = it.collect();
    for w in v.windows(2) {
        if w[0] == w[1] {
            println!("repeat {:?}", w[0]);
            return Some(w[0].clone());
        }
    }
    None
}

fn show_all<I>(it: I) -> usize
where
    I::Item: Debug,
    I: IntoIterator,
{
    let mut n = 0;
    for x in it {
        println!("{:?}", x);
        n += 1;
    }
    n
}

fn largest<I>(it: I) -> Option<I::Item>
where
    I: Iterator,
    I::Item: PartialOrd + Copy,
{
    let mut best = None;
    for x in it {
        match best {
            None => best = Some(x),
            Some(b) => {
                if x > b {
                    best = Some(x);
                }
            }
        }
    }
    best
}

struct Joined<I> {
    it: I,
}

impl<I> Joined<I>
where
    I: Iterator,
    I::Item: Display,
{
    fn join(self, sep: &str) -> String {
        let mut out = String::new();
        for x in self.it {
            if !out.is_empty() {
                out.push_str(sep);
            }
            out.push_str(&format!("{}", x));
        }
        out
    }
}

fn main() {
    println!("{:?}", first_repeat([1, 2, 2, 3].into_iter()));
    println!("{:?}", first_repeat("abc".chars()));
    println!("{}", show_all(vec![String::from("x"), String::from("y")]));
    println!("{:?}", largest([3.5, 9.25, 1.0].into_iter()));
    println!("{:?}", largest("hello".chars()));
    println!("{}", Joined { it: [4, 5, 6].into_iter() }.join("-"));
    println!("{}", Joined { it: "ab".chars() }.join(", "));
}
