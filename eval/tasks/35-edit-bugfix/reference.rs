use std::io::{self, BufRead};

fn main() {
    let mut best: i64 = 0;
    let mut seen = false;
    let mut position = 0;
    for line in io::stdin().lock().lines() {
        let value = line.unwrap().trim().parse::<i64>().unwrap();
        position += 1;
        if !seen || value > best {
            best = value;
            seen = true;
        }
        println!("{}: {}", position, best);
    }
    println!("max {}", best);
}
