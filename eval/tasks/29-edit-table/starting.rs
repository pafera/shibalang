use std::io::{self, BufRead};

struct Row {
    name: String,
    score: i64,
}

fn main() {
    let mut rows: Vec<Row> = Vec::new();
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let fields: Vec<&str> = text.split_whitespace().collect();
        if fields.len() != 2 {
            continue;
        }
        rows.push(Row {
            name: fields[0].to_string(),
            score: fields[1].parse::<i64>().unwrap(),
        });
    }
    for row in &rows {
        println!("{} {}", row.name, row.score);
    }
    println!("rows {}", rows.len());
}
