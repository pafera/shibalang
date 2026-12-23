use std::collections::HashMap;
use std::io::Read;

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    let mut counts: HashMap<String, u32> = HashMap::new();
    let mut total = 0;
    for word in text.split(|c: char| !c.is_ascii_alphabetic()) {
        if word.is_empty() {
            continue;
        }
        *counts.entry(word.to_ascii_lowercase()).or_insert(0) += 1;
        total += 1;
    }
    let mut entries: Vec<(String, u32)> = counts.into_iter().collect();
    entries.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    for (word, count) in &entries {
        println!("{word} {count}");
    }
    println!("total {total} distinct {}", entries.len());
}
