use std::collections::HashMap;

fn main() {
    let n = 20000000;
    let mut text = String::new();
    let mut seed: i64 = 42;
    for _ in 0..n {
        seed = (seed * 1103515245 + 12345) % 2147483648;
        let index = (seed / 65536) % 4;
        text.push(match index {
            0 => 'A',
            1 => 'C',
            2 => 'G',
            _ => 'T',
        });
    }
    let letters: Vec<char> = text.chars().collect();
    let mut counts: HashMap<String, i64> = HashMap::new();
    for pair in letters.windows(2) {
        let key: String = pair.iter().collect();
        *counts.entry(key).or_insert(0) += 1;
    }
    let total: i64 = counts.values().sum();
    let aa = *counts.get("AA").unwrap_or(&0);
    println!("pairs {} aa {} kinds {}", total, aa, counts.len());
}
