mod ledger;

use ledger::{Entry, total, totals};
use std::io::{self, BufRead};

fn main() {
    let mut entries: Vec<Entry> = Vec::new();
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let parts: Vec<&str> = text.split_whitespace().collect();
        if parts.len() != 2 {
            continue;
        }
        entries.push(Entry {
            category: parts[0].to_string(),
            amount: parts[1].parse::<i64>().unwrap(),
        });
    }
    for (category, sum) in totals(&entries) {
        println!("{} {}", category, sum);
    }
    println!("grand {}", total(&entries));
    println!("entries {}", entries.len());
}
