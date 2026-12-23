use std::io::{self, BufRead};

trait Source {
    type Item;
    fn next(&mut self) -> Option<Self::Item>;
}

struct Countdown {
    left: i64,
}

impl Source for Countdown {
    type Item = i64;
    fn next(&mut self) -> Option<i64> {
        if self.left <= 0 {
            return None;
        }
        let value = self.left;
        self.left -= 1;
        Some(value)
    }
}

struct Words {
    items: Vec<String>,
    cursor: usize,
}

impl Source for Words {
    type Item = String;
    fn next(&mut self) -> Option<String> {
        if self.cursor >= self.items.len() {
            return None;
        }
        let value = self.items[self.cursor].clone();
        self.cursor += 1;
        Some(value)
    }
}

fn drain<S: Source>(source: &mut S) -> usize {
    let mut n = 0;
    while source.next().is_some() {
        n += 1;
    }
    n
}

fn main() {
    let mut count: i64 = 0;
    let mut words: Vec<String> = Vec::new();
    let mut seen = 0;
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        seen += 1;
        if seen == 1 {
            count = text.trim().parse::<i64>().unwrap();
        } else {
            words.push(text);
        }
    }
    let mut summing = Countdown { left: count };
    let mut total: i64 = 0;
    while let Some(value) = summing.next() {
        total += value;
    }
    let mut again = Countdown { left: count };
    let numbers = drain(&mut again);
    let mut list = Words { items: words, cursor: 0 };
    let word_count = drain(&mut list);
    println!("numbers {}", numbers);
    println!("words {}", word_count);
    println!("total {}", total);
}
