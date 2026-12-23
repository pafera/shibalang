use std::io::Read;

struct Registry<'a> {
    callbacks: Vec<Box<dyn FnMut(i32) + 'a>>,
}

impl<'a> Registry<'a> {
    fn new() -> Self {
        Registry {
            callbacks: Vec::new(),
        }
    }

    fn add(&mut self, f: Box<dyn FnMut(i32) + 'a>) {
        self.callbacks.push(f);
    }

    fn fire(&mut self, x: i32) {
        for f in self.callbacks.iter_mut() {
            f(x);
        }
    }
}

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    let mut sum = 0;
    let mut evens: Vec<i32> = Vec::new();
    let mut best: Option<i32> = None;
    {
        let mut reg = Registry::new();
        reg.add(Box::new(|x| sum += x));
        reg.add(Box::new(|x| {
            if x % 2 == 0 {
                evens.push(x);
            }
        }));
        reg.add(Box::new(|x| {
            if best.is_none_or(|b| x > b) {
                best = Some(x);
            }
        }));
        for word in text.split_whitespace() {
            reg.fire(word.parse().unwrap());
        }
    }
    println!("sum={sum}");
    println!("evens={evens:?}");
    match best {
        Some(m) => println!("max={m}"),
        None => println!("max=none"),
    }
}
