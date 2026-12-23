// An operand typed through a projection (`nth` is
// `Option<<Chars as Iterator>::Item>`) is normalized before the operator's
// `PartialEq`/`PartialOrd` obligation.
fn mode_is_read(s: &str) -> bool {
    let Some(mode) = s.split_whitespace().next() else {
        return false;
    };
    mode.chars().nth(0) == Some('r')
}

fn starts_with<I: Iterator<Item = char>>(mut it: I, c: char) -> bool {
    it.next() == Some(c)
}

fn first_below<I: Iterator<Item = u8>>(mut it: I, bound: u8) -> bool {
    it.next() < Some(bound)
}

fn main() {
    println!("{}", "r".chars().nth(0) == Some('r'));
    println!("{} {}", mode_is_read("rw x"), mode_is_read("w"));
    if let Some(word) = "ab cd".split_whitespace().next() {
        println!("{}", word.chars().last() < Some('c'));
    }
    match "q".chars().next() == Some('q') {
        true => println!("yes"),
        false => println!("no"),
    }
    println!("{}", "xyz".chars().nth(5) != Some('z'));
    println!("{}", starts_with("rust".chars(), 'r'));
    println!("{}", first_below(vec![1u8, 2].into_iter(), 2));
    println!("{}", first_below(vec![3u8].into_iter(), 2));
    let v: Vec<i32> = vec![3, 4];
    println!("{}", v.iter().max() >= Some(&4));
}
