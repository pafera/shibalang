use std::io::BufRead;

enum Expr {
    Num(i64),
    Bin(char, Box<Expr>, Box<Expr>),
}

fn parse(line: &str) -> Option<Expr> {
    let mut stack: Vec<Expr> = Vec::new();
    for token in line.split(' ') {
        match token {
            "+" | "-" | "*" | "/" => {
                let right = stack.pop()?;
                let left = stack.pop()?;
                let op = token.chars().next().unwrap();
                stack.push(Expr::Bin(op, Box::new(left), Box::new(right)));
            }
            _ => stack.push(Expr::Num(token.parse().ok()?)),
        }
    }
    if stack.len() == 1 { stack.pop() } else { None }
}

fn infix(e: &Expr) -> String {
    match e {
        Expr::Num(n) => n.to_string(),
        Expr::Bin(op, l, r) => format!("({} {} {})", infix(l), op, infix(r)),
    }
}

fn eval(e: &Expr) -> Result<i64, String> {
    match e {
        Expr::Num(n) => Ok(*n),
        Expr::Bin(op, l, r) => {
            let a = eval(l)?;
            let b = eval(r)?;
            match op {
                '+' => Ok(a + b),
                '-' => Ok(a - b),
                '*' => Ok(a * b),
                _ if b == 0 => Err("division by zero".to_string()),
                _ => Ok(a / b),
            }
        }
    }
}

fn main() {
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        match parse(&line) {
            None => println!("malformed"),
            Some(e) => match eval(&e) {
                Ok(v) => println!("{} = {}", infix(&e), v),
                Err(msg) => println!("{} = error: {}", infix(&e), msg),
            },
        }
    }
}
