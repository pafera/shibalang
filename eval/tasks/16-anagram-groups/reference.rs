use std::collections::{BTreeSet, HashMap};
use std::io::Read;

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    let mut groups: HashMap<String, BTreeSet<String>> = HashMap::new();
    for word in text.split_whitespace() {
        let mut letters: Vec<char> = word.chars().collect();
        letters.sort();
        let key: String = letters.into_iter().collect();
        groups.entry(key).or_default().insert(word.to_string());
    }
    let mut entries: Vec<(String, BTreeSet<String>)> = groups.into_iter().collect();
    entries.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
    let mut printed = 0;
    let mut singles = 0;
    for (key, words) in &entries {
        if words.len() < 2 {
            singles += 1;
            continue;
        }
        printed += 1;
        let list: Vec<&str> = words.iter().map(|w| w.as_str()).collect();
        println!("{key}: {}", list.join(" "));
    }
    println!("groups {printed} singles {singles}");
}
