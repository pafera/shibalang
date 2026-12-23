use std::io::{self, BufRead};

fn main() {
    let mut best: i64 = 0;
    let mut position = 0;
    for line in io::stdin().lock().lines() {
        let value = line.unwrap().trim().parse::<i64>().unwrap();
        position += 1;
        if value > best {
            best = value;
        }
        println!("{}: {}", position, best);
    }
    println!("max {}", best);
}
