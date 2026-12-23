use std::io::BufRead;

struct Stack<T> {
    items: Vec<T>,
}

impl<T> Stack<T> {
    fn new() -> Self {
        Stack { items: Vec::new() }
    }
    fn push(&mut self, item: T) {
        self.items.push(item);
    }
    fn pop(&mut self) -> Option<T> {
        self.items.pop()
    }
    fn peek(&self) -> Option<&T> {
        self.items.last()
    }
    fn len(&self) -> usize {
        self.items.len()
    }
    fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

fn run(values: &mut Stack<i64>, line: &str) -> Result<(), &'static str> {
    let words: Vec<&str> = line.split(' ').collect();
    match words[0] {
        "push" => values.push(words[1].parse().unwrap()),
        "pop" => println!("{}", values.pop().ok_or("empty")?),
        "peek" => println!("{}", values.peek().ok_or("empty")?),
        "dup" => {
            let top = *values.peek().ok_or("empty")?;
            values.push(top);
        }
        "add" | "sub" | "mul" => {
            if values.len() < 2 {
                return Err("need two values");
            }
            let b = values.pop().unwrap();
            let a = values.pop().unwrap();
            values.push(match words[0] {
                "add" => a + b,
                "sub" => a - b,
                _ => a * b,
            });
        }
        "size" => println!("{}", values.len()),
        other => panic!("unknown command {other}"),
    }
    Ok(())
}

fn main() {
    let mut values: Stack<i64> = Stack::new();
    let mut history: Stack<String> = Stack::new();
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        match run(&mut values, &line) {
            Ok(()) => history.push(line),
            Err(msg) => println!("error: {msg}"),
        }
    }
    println!("history:");
    while !history.is_empty() {
        println!("{}", history.pop().unwrap());
    }
}
