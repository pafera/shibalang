mod stack;

use stack::Stack;
use std::io::{self, BufRead};

fn apply(stack: &mut Stack<i64>, op: &str) -> bool {
    let right = stack.pop();
    let left = stack.pop();
    match (left, right) {
        (Some(a), Some(b)) => {
            stack.push(match op {
                "+" => a + b,
                "-" => a - b,
                _ => a * b,
            });
            true
        }
        _ => false,
    }
}

fn main() {
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let mut stack: Stack<i64> = Stack::new();
        let mut ok = true;
        for token in text.split_whitespace() {
            if token == "+" || token == "-" || token == "*" {
                if !apply(&mut stack, token) {
                    ok = false;
                }
            } else {
                stack.push(token.parse::<i64>().unwrap());
            }
        }
        if ok && stack.len() == 1 {
            println!("{}", stack.pop().unwrap());
        } else {
            println!("malformed");
        }
    }
}
