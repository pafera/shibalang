enum Value {
    Null,
    Num(i64),
    Str(String),
    Arr(Vec<Value>),
    Obj(Vec<Field>),
}

struct Field {
    key: String,
    value: Value,
}

struct Stats {
    nodes: i64,
    sum: i64,
    bytes: i64,
    deepest: i64,
}

fn next(seed: &mut i64) -> i64 {
    *seed = (*seed * 1103515245 + 12345) % 2147483648;
    *seed / 65536
}

fn gen(out: &mut String, seed: &mut i64, depth: i64) {
    let mut r = next(seed) % 8;
    if depth >= 5 {
        r %= 4;
    }
    if r == 0 {
        out.push_str("null");
    } else if r < 3 {
        out.push_str(&next(seed).to_string());
    } else if r == 3 {
        out.push_str(&format!("\"s{}\"", next(seed) % 1000));
    } else if r < 6 {
        let count = next(seed) % 4 + 1;
        out.push('[');
        for j in 0..count {
            if j > 0 {
                out.push(',');
            }
            gen(out, seed, depth + 1);
        }
        out.push(']');
    } else {
        let count = next(seed) % 4 + 1;
        out.push('{');
        for j in 0..count {
            if j > 0 {
                out.push(',');
            }
            out.push_str(&format!("\"k{}\":", j));
            gen(out, seed, depth + 1);
        }
        out.push('}');
    }
}

struct Parser {
    src: Vec<u8>,
    pos: usize,
}

impl Parser {
    fn skip_ws(&mut self) {
        while self.pos < self.src.len() && (self.src[self.pos] == b' ' || self.src[self.pos] == b'\n') {
            self.pos += 1;
        }
    }

    fn parse_string(&mut self) -> String {
        self.pos += 1;
        let mut s = String::new();
        while self.src[self.pos] != b'"' {
            s.push(self.src[self.pos] as char);
            self.pos += 1;
        }
        self.pos += 1;
        s
    }

    fn parse_value(&mut self) -> Value {
        self.skip_ws();
        let c = self.src[self.pos];
        if c == b'n' {
            self.pos += 4;
            return Value::Null;
        }
        if c == b'"' {
            return Value::Str(self.parse_string());
        }
        if c == b'[' {
            self.pos += 1;
            let mut items: Vec<Value> = Vec::new();
            loop {
                items.push(self.parse_value());
                self.skip_ws();
                let d = self.src[self.pos];
                self.pos += 1;
                if d == b']' {
                    break;
                }
            }
            return Value::Arr(items);
        }
        if c == b'{' {
            self.pos += 1;
            let mut fields: Vec<Field> = Vec::new();
            loop {
                self.skip_ws();
                let key = self.parse_string();
                self.pos += 1;
                let value = self.parse_value();
                fields.push(Field { key, value });
                self.skip_ws();
                let d = self.src[self.pos];
                self.pos += 1;
                if d == b'}' {
                    break;
                }
            }
            return Value::Obj(fields);
        }
        let mut n: i64 = 0;
        while self.pos < self.src.len() && self.src[self.pos] >= b'0' && self.src[self.pos] <= b'9' {
            n = n * 10 + (self.src[self.pos] - b'0') as i64;
            self.pos += 1;
        }
        Value::Num(n)
    }
}

fn walk(value: &Value, depth: i64, stats: &mut Stats) {
    stats.nodes += 1;
    if depth > stats.deepest {
        stats.deepest = depth;
    }
    match value {
        Value::Null => {}
        Value::Num(n) => stats.sum += *n,
        Value::Str(s) => stats.bytes += s.len() as i64,
        Value::Arr(items) => {
            for item in items.iter() {
                walk(item, depth + 1, stats);
            }
        }
        Value::Obj(fields) => {
            for field in fields.iter() {
                stats.bytes += field.key.len() as i64;
                walk(&field.value, depth + 1, stats);
            }
        }
    }
}

fn main() {
    let mut text = String::new();
    let mut seed: i64 = 17;
    for _ in 0..270000 {
        gen(&mut text, &mut seed, 0);
        text.push('\n');
    }
    let mut parser = Parser { src: text.as_bytes().to_vec(), pos: 0 };
    let mut stats = Stats { nodes: 0, sum: 0, bytes: 0, deepest: 0 };
    let mut docs = 0;
    loop {
        parser.skip_ws();
        if parser.pos >= parser.src.len() {
            break;
        }
        let doc = parser.parse_value();
        walk(&doc, 0, &mut stats);
        docs += 1;
    }
    println!("len {} docs {} nodes {} sum {} bytes {} deepest {}", text.len(), docs, stats.nodes, stats.sum, stats.bytes, stats.deepest);
}
