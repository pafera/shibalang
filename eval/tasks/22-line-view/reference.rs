struct View<'a> {
    data: &'a str,
}

impl<'a> View<'a> {
    fn vowels(&self) -> usize {
        let mut n = 0;
        for c in self.data.chars() {
            if c == 'a' || c == 'e' || c == 'i' || c == 'o' || c == 'u' {
                n += 1;
            }
        }
        n
    }

    fn longest(&self) -> &str {
        let mut best = "";
        for word in self.data.split_whitespace() {
            if word.len() > best.len() {
                best = word;
            }
        }
        best
    }

    fn letters(&self) -> usize {
        self.data.len()
    }
}

fn main() {
    use std::io::{self, BufRead};
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let view = View { data: text.as_str() };
        let longest = view.longest();
        let word = if longest.is_empty() { "-" } else { longest };
        println!(
            "vowels {} longest {} letters {}",
            view.vowels(),
            word,
            view.letters()
        );
    }
}
