// `String: FromIterator<&char>`.
fn main() {
    let chars = vec!['a', 'b', 'c'];
    let s: String = chars.iter().collect();
    println!("{}", s);
    let t = chars.iter().rev().collect::<String>();
    println!("{}", t);
    let u: String = ['y', 'z'].iter().collect();
    println!("{}", u);
    extend_cases();
}

fn extend_cases() {
    let chars = vec!['a', 'b', 'c'];
    let mut s = String::new();
    s.extend(chars.iter());
    s.extend(chars.clone());
    s.extend(vec!["x", "y"]);
    s.extend(vec![String::from("p"), String::from("q")]);
    s.extend("hi".chars().rev());
    println!("{}", s);
}
