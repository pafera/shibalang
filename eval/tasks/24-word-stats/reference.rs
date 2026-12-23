use std::io::{self, BufRead};

fn main() {
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let words: Vec<&str> = text.split_whitespace().collect();
        let count = words.iter().count();
        let letters = words.iter().fold(0, |total: usize, word: &&str| total + word.len());
        let long = words
            .iter()
            .fold(0, |total: usize, word: &&str| {
                if word.len() > 4 { total + 1 } else { total }
            });
        let all_alpha = words.iter().all(|word: &&str| {
            let first = word.chars().next().unwrap();
            first.is_ascii_alphabetic()
        });
        let any_digit = words
            .iter()
            .any(|word: &&str| word.chars().any(|c| c.is_ascii_digit()));
        let best = words.iter().fold("", |best: &str, word: &&str| {
            if word.len() > best.len() { word } else { best }
        });
        let longest = if best.is_empty() { "-" } else { best };
        println!(
            "words {} letters {} long {} all {} any {} longest {}",
            count, letters, long, all_alpha, any_digit, longest
        );
    }
}
