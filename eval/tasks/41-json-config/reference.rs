use std::io::{self, BufRead};

enum Value {
    Text(String),
    Int(i64),
    Bool(bool),
    Other,
}

struct Config {
    name: String,
    port: i64,
    debug: bool,
    owner: Option<String>,
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Parser<'a> {
    fn skip(&mut self) {
        while self.at < self.bytes.len() && self.bytes[self.at].is_ascii_whitespace() {
            self.at += 1;
        }
    }

    fn eat(&mut self, byte: u8) -> Option<()> {
        self.skip();
        if self.bytes.get(self.at) == Some(&byte) {
            self.at += 1;
            Some(())
        } else {
            None
        }
    }

    fn string(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let start = self.at;
        while *self.bytes.get(self.at)? != b'"' {
            self.at += 1;
        }
        let text = String::from_utf8(self.bytes[start..self.at].to_vec()).ok()?;
        self.at += 1;
        Some(text)
    }

    fn value(&mut self) -> Option<Value> {
        self.skip();
        match *self.bytes.get(self.at)? {
            b'"' => Some(Value::Text(self.string()?)),
            b't' | b'f' => {
                let word = if self.bytes[self.at..].starts_with(b"true") {
                    4
                } else if self.bytes[self.at..].starts_with(b"false") {
                    5
                } else {
                    return None;
                };
                let truth = word == 4;
                self.at += word;
                Some(Value::Bool(truth))
            }
            b'-' | b'0'..=b'9' => {
                let start = self.at;
                self.at += 1;
                while self.at < self.bytes.len() && self.bytes[self.at].is_ascii_digit() {
                    self.at += 1;
                }
                let text = std::str::from_utf8(&self.bytes[start..self.at]).ok()?;
                Some(Value::Int(text.parse().ok()?))
            }
            b'[' | b'{' | b'n' => self.skip_other(),
            _ => None,
        }
    }

    // Members this program ignores: nested values made of simple tokens.
    fn skip_other(&mut self) -> Option<Value> {
        let mut depth = 0;
        loop {
            let byte = *self.bytes.get(self.at)?;
            self.at += 1;
            match byte {
                b'[' | b'{' => depth += 1,
                b']' | b'}' => depth -= 1,
                b'n' => self.at += 3,
                _ => {}
            }
            if depth == 0 {
                return Some(Value::Other);
            }
        }
    }
}

fn parse(text: &str) -> Option<Config> {
    let mut parser = Parser {
        bytes: text.as_bytes(),
        at: 0,
    };
    parser.eat(b'{')?;
    let mut name = None;
    let mut port = 8080;
    let mut debug = false;
    let mut owner = None;
    loop {
        let key = parser.string()?;
        parser.eat(b':')?;
        let value = parser.value()?;
        match (key.as_str(), value) {
            ("server-name", Value::Text(t)) => name = Some(t),
            ("port", Value::Int(n)) => port = n,
            ("debug", Value::Bool(b)) => debug = b,
            ("owner", Value::Text(t)) => owner = Some(t),
            ("server-name" | "port" | "debug" | "owner", _) => return None,
            _ => {}
        }
        if parser.eat(b',').is_some() {
            continue;
        }
        parser.eat(b'}')?;
        break;
    }
    parser.skip();
    if parser.at != parser.bytes.len() {
        return None;
    }
    Some(Config {
        name: name?,
        port,
        debug,
        owner,
    })
}

fn write(config: &Config) -> String {
    let mut out = format!(
        "{{\"server-name\":\"{}\",\"port\":{},\"debug\":{}",
        config.name, config.port, config.debug
    );
    if let Some(owner) = &config.owner {
        out.push_str(&format!(",\"owner\":\"{}\"", owner));
    }
    out.push('}');
    out
}

fn main() {
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        if text.trim().is_empty() {
            continue;
        }
        match parse(&text) {
            Some(config) => {
                let first = write(&config);
                let second = write(&parse(&first).unwrap());
                println!("{} roundtrip={}", first, first == second);
            }
            None => println!("error"),
        }
    }
}
