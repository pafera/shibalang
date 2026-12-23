use std::io::Read;

struct Record<'a> {
    name: &'a str,
    dept: &'a str,
    score: u32,
}

fn parse(line: &str) -> Option<Record<'_>> {
    let mut parts = line.split(':');
    let name = parts.next()?;
    let dept = parts.next()?;
    let score = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(Record { name, dept, score })
}

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    let mut records: Vec<Record> = Vec::new();
    let mut bad = 0;
    for line in text.lines() {
        match parse(line) {
            Some(r) => records.push(r),
            None => bad += 1,
        }
    }
    records.sort_by(|a, b| a.dept.cmp(b.dept).then(a.name.cmp(b.name)));
    for r in &records {
        println!("{} {} {}", r.dept, r.name, r.score);
    }
    println!("bad: {bad}");
}
