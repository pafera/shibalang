use std::io::{self, BufRead};

fn grade(score: i64) -> &'static str {
    if score >= 90 {
        "A"
    } else if score >= 70 {
        "B"
    } else {
        "C"
    }
}

fn main() {
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() != 2 {
            continue;
        }
        let score = fields[1].parse::<i64>().unwrap();
        println!(
            "{{\"name\":\"{}\",\"score\":\"{}\",\"grade\":\"{}\"}}",
            fields[0],
            fields[1],
            grade(score)
        );
    }
}
