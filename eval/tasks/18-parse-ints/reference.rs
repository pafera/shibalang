use std::fmt;
use std::io::BufRead;

enum ParseError {
    Empty,
    NoDigits,
    InvalidChar(char, usize),
    OutOfRange,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            ParseError::Empty => write!(f, "empty"),
            ParseError::NoDigits => write!(f, "no digits"),
            ParseError::InvalidChar(c, i) => write!(f, "invalid character '{c}' at index {i}"),
            ParseError::OutOfRange => write!(f, "out of range"),
        }
    }
}

fn parse_i32(text: &str) -> Result<i32, ParseError> {
    if text.is_empty() {
        return Err(ParseError::Empty);
    }
    let bytes = text.as_bytes();
    let (negative, start) = match bytes[0] {
        b'-' => (true, 1),
        b'+' => (false, 1),
        _ => (false, 0),
    };
    for (i, &b) in bytes.iter().enumerate().skip(start) {
        if !b.is_ascii_digit() {
            return Err(ParseError::InvalidChar(b as char, i));
        }
    }
    if start == bytes.len() {
        return Err(ParseError::NoDigits);
    }
    let mut value: i64 = 0;
    for &b in &bytes[start..] {
        value = value * 10 + i64::from(b - b'0');
        if value > 2_147_483_648 {
            return Err(ParseError::OutOfRange);
        }
    }
    let value = if negative { -value } else { value };
    i32::try_from(value).map_err(|_| ParseError::OutOfRange)
}

fn main() {
    let mut sum: i64 = 0;
    let mut ok = 0;
    let mut errors = 0;
    for (n, line) in std::io::stdin().lock().lines().enumerate() {
        let line = line.unwrap();
        match parse_i32(line.trim_matches(|c| c == ' ' || c == '\t')) {
            Ok(v) => {
                println!("line {}: ok {v}", n + 1);
                sum += i64::from(v);
                ok += 1;
            }
            Err(e) => {
                println!("line {}: error: {e}", n + 1);
                errors += 1;
            }
        }
    }
    println!("sum {sum}");
    println!("ok {ok} errors {errors}");
}
