use std::fmt::{self, Display};
use std::io::{self, BufRead};

enum Error {
    Fields(usize),
    LongName,
    NotANumber(String),
    OutOfRange(i64),
}

impl Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Error::Fields(n) => write!(formatter, "expected 2 fields, got {}", n),
            Error::LongName => formatter.write_str("name is longer than 8 characters"),
            Error::NotANumber(text) => write!(formatter, "not a number: {}", text),
            Error::OutOfRange(n) => write!(formatter, "score out of range: {}", n),
        }
    }
}

struct Record {
    name: String,
    score: i64,
}

fn parse_score(text: &str) -> Result<i64, Error> {
    let value = text
        .parse::<i64>()
        .map_err(|_| Error::NotANumber(text.to_string()))?;
    if !(0..=100).contains(&value) {
        return Err(Error::OutOfRange(value));
    }
    Ok(value)
}

fn parse_record(text: &str) -> Result<Record, Error> {
    let fields: Vec<&str> = text.split_whitespace().collect();
    if fields.len() != 2 {
        return Err(Error::Fields(fields.len()));
    }
    if fields[0].len() > 8 {
        return Err(Error::LongName);
    }
    let score = parse_score(fields[1])?;
    Ok(Record {
        name: fields[0].to_string(),
        score,
    })
}

fn main() {
    let mut valid = 0;
    let mut invalid = 0;
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        match parse_record(text.as_str()) {
            Ok(record) => {
                println!("ok {} {}", record.name, record.score);
                valid += 1;
            }
            Err(why) => {
                println!("error: {}", why);
                invalid += 1;
            }
        }
    }
    println!("valid {} invalid {}", valid, invalid);
}
