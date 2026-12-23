use std::io::Read;

struct SkipRepeats<'a, I: Iterator<Item = &'a str>> {
    inner: I,
    last: Option<&'a str>,
}

impl<'a, I: Iterator<Item = &'a str>> SkipRepeats<'a, I> {
    fn new(inner: I) -> Self {
        SkipRepeats { inner, last: None }
    }
}

impl<'a, I: Iterator<Item = &'a str>> Iterator for SkipRepeats<'a, I> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        loop {
            let item = self.inner.next()?;
            if self.last != Some(item) {
                self.last = Some(item);
                return Some(item);
            }
        }
    }
}

fn main() {
    let mut text = String::new();
    std::io::stdin().read_to_string(&mut text).unwrap();
    let total = text.split_whitespace().count();
    let kept: Vec<&str> = SkipRepeats::new(text.split_whitespace()).collect();
    println!("kept: {}", kept.join(" "));
    println!("dropped: {}", total - kept.len());
}
