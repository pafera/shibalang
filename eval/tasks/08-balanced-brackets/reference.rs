use std::io::BufRead;

fn check(line: &str) -> String {
    let mut open: Vec<(usize, char)> = Vec::new();
    for (i, c) in line.chars().enumerate() {
        let want = match c {
            '(' | '[' | '{' => {
                open.push((i, c));
                continue;
            }
            ')' => '(',
            ']' => '[',
            '}' => '{',
            _ => continue,
        };
        match open.pop() {
            Some((_, o)) if o == want => {}
            _ => return format!("mismatch at {i}"),
        }
    }
    match open.last() {
        Some((i, _)) => format!("unclosed at {i}"),
        None => "ok".to_string(),
    }
}

fn main() {
    for line in std::io::stdin().lock().lines() {
        println!("{}", check(&line.unwrap()));
    }
}
