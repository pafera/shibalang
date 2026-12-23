use std::io::BufRead;

#[derive(Clone)]
struct Record {
    name: String,
    dept: String,
    age: u32,
    score: u32,
}

fn print(r: &Record) {
    println!("{} {} {} {}", r.name, r.dept, r.age, r.score);
}

fn main() {
    let mut records: Vec<Record> = Vec::new();
    for line in std::io::stdin().lock().lines().skip(1) {
        let line = line.unwrap();
        let f: Vec<&str> = line.split(',').collect();
        records.push(Record {
            name: f[0].to_string(),
            dept: f[1].to_string(),
            age: f[2].parse().unwrap(),
            score: f[3].parse().unwrap(),
        });
    }
    println!("by score:");
    records.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.name.cmp(&b.name)));
    records.iter().for_each(print);
    println!("by dept, age:");
    records.sort_by(|a, b| {
        a.dept
            .cmp(&b.dept)
            .then(a.age.cmp(&b.age))
            .then_with(|| a.name.cmp(&b.name))
    });
    records.iter().for_each(print);
    println!("best per dept:");
    let mut best: Vec<Record> = Vec::new();
    for r in &records {
        match best.iter_mut().find(|b| b.dept == r.dept) {
            Some(b) => {
                if r.score > b.score || (r.score == b.score && r.name < b.name) {
                    *b = r.clone();
                }
            }
            None => best.push(r.clone()),
        }
    }
    for b in &best {
        println!("{} {} {}", b.dept, b.name, b.score);
    }
    let total: u32 = records.iter().map(|r| r.score).sum();
    println!("mean score {:.2}", total as f64 / records.len() as f64);
}
