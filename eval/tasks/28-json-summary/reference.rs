use std::io::{self, BufRead};

enum Json {
    Bool(bool),
    Number(f64),
    Text(String),
    Array(Vec<Json>),
    Object(Vec<(String, Json)>),
}

struct Parser<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Parser<'a> {
    fn skip(&mut self) {
        while self.at < self.bytes.len() && (self.bytes[self.at] as char).is_whitespace() {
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

    fn text(&mut self) -> Option<String> {
        self.eat(b'"')?;
        let mut out = String::new();
        while let Some(&byte) = self.bytes.get(self.at) {
            self.at += 1;
            match byte {
                b'"' => return Some(out),
                b'\\' => {
                    let escaped = *self.bytes.get(self.at)?;
                    self.at += 1;
                    out.push(match escaped {
                        b'n' => '\n',
                        b't' => '\t',
                        b'"' => '"',
                        b'\\' => '\\',
                        other => other as char,
                    });
                }
                other => out.push(other as char),
            }
        }
        None
    }

    fn value(&mut self) -> Option<Json> {
        self.skip();
        match self.bytes.get(self.at)? {
            b'{' => {
                self.at += 1;
                let mut fields = Vec::new();
                self.skip();
                if self.bytes.get(self.at) == Some(&b'}') {
                    self.at += 1;
                    return Some(Json::Object(fields));
                }
                loop {
                    let key = self.text()?;
                    self.eat(b':')?;
                    let value = self.value()?;
                    fields.push((key, value));
                    self.skip();
                    match self.bytes.get(self.at)? {
                        b',' => self.at += 1,
                        b'}' => {
                            self.at += 1;
                            return Some(Json::Object(fields));
                        }
                        _ => return None,
                    }
                }
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                self.skip();
                if self.bytes.get(self.at) == Some(&b']') {
                    self.at += 1;
                    return Some(Json::Array(items));
                }
                loop {
                    items.push(self.value()?);
                    self.skip();
                    match self.bytes.get(self.at)? {
                        b',' => self.at += 1,
                        b']' => {
                            self.at += 1;
                            return Some(Json::Array(items));
                        }
                        _ => return None,
                    }
                }
            }
            b'"' => self.text().map(Json::Text),
            b't' => self.literal("true", Json::Bool(true)),
            b'f' => self.literal("false", Json::Bool(false)),
            b'n' => self.literal("null", Json::Bool(false)),
            _ => {
                let start = self.at;
                while self.at < self.bytes.len()
                    && matches!(self.bytes[self.at], b'-' | b'+' | b'.' | b'e' | b'E' | b'0'..=b'9')
                {
                    self.at += 1;
                }
                let text = std::str::from_utf8(&self.bytes[start..self.at]).ok()?;
                text.parse::<f64>().ok().map(Json::Number)
            }
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Option<Json> {
        if self.bytes[self.at..].starts_with(word.as_bytes()) {
            self.at += word.len();
            Some(value)
        } else {
            None
        }
    }
}

fn parse(line: &str) -> Option<Json> {
    let mut parser = Parser {
        bytes: line.as_bytes(),
        at: 0,
    };
    let value = parser.value()?;
    parser.skip();
    if parser.at == parser.bytes.len() {
        Some(value)
    } else {
        None
    }
}

fn main() {
    for line in io::stdin().lock().lines() {
        let text = line.unwrap();
        let Some(Json::Object(fields)) = parse(&text) else {
            println!("malformed");
            continue;
        };
        let mut name = "";
        let mut count: i64 = 0;
        let mut sum: i64 = 0;
        let mut largest: i64 = 0;
        let mut active = false;
        for (key, value) in &fields {
            match (key.as_str(), value) {
                ("name", Json::Text(text)) => name = text,
                ("items", Json::Array(items)) => {
                    for item in items {
                        if let Json::Number(number) = item {
                            let number = *number as i64;
                            if count == 0 || number > largest {
                                largest = number;
                            }
                            count += 1;
                            sum += number;
                        }
                    }
                }
                ("active", Json::Bool(flag)) => active = *flag,
                _ => {}
            }
        }
        let flag = if active { "yes" } else { "no" };
        println!("{} {} {} {} {}", name, count, sum, largest, flag);
    }
}
