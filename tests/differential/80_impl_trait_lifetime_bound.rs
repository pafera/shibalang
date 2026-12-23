// `impl Trait + '_` and `+ 'a` in return position.
struct Bag {
    items: Vec<i32>,
}

impl Bag {
    fn evens(&self) -> impl Iterator<Item = &i32> + '_ {
        self.items.iter().filter(|x| *x % 2 == 0)
    }
}

fn firsts<'a>(words: &'a [String]) -> impl Iterator<Item = char> + 'a {
    words.iter().filter_map(|w| w.chars().next())
}

fn main() {
    let b = Bag { items: vec![1, 2, 3, 4] };
    println!("{:?}", b.evens().collect::<Vec<_>>());
    let words = vec![String::from("hi"), String::from("yo")];
    println!("{:?}", firsts(&words).collect::<String>());
}
