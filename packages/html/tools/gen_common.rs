use html5ever::tendril::StrTendril;
use html5ever::tokenizer::states;
use html5ever::tokenizer::{
    BufferQueue, TagKind, Token, TokenSink, TokenSinkResult, Tokenizer, TokenizerOpts,
};
use markup5ever::TokenizerResult;
use std::cell::RefCell;

pub struct Lcg(pub u64);
impl Lcg {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        self.0 >> 33
    }
    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// JSON string: `\\`, `"`, controls < 0x20 as \u00xx; all else raw.
pub fn esc(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            c if (c as u32) < 0x20 => o.push_str(&format!("\\u{:04x}", c as u32)),
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn opt(s: &Option<StrTendril>) -> String {
    match s {
        Some(t) => esc(t),
        None => "null".to_string(),
    }
}

pub struct Sink {
    pub toks: RefCell<Vec<String>>,
    pub cdata: bool,
}

impl TokenSink for Sink {
    type Handle = ();
    fn process_token(&self, token: Token, _line: u64) -> TokenSinkResult<()> {
        let s = match token {
            Token::DoctypeToken(d) => format!(
                "[\"Doctype\",{},{},{},{}]",
                opt(&d.name),
                opt(&d.public_id),
                opt(&d.system_id),
                d.force_quirks
            ),
            Token::TagToken(t) => {
                let attrs: Vec<String> = t
                    .attrs
                    .iter()
                    .map(|a| format!("[{},{}]", esc(&a.name.local), esc(&a.value)))
                    .collect();
                format!(
                    "[\"{}\",{},[{}],{}]",
                    if t.kind == TagKind::StartTag { "StartTag" } else { "EndTag" },
                    esc(&t.name),
                    attrs.join(","),
                    t.self_closing
                )
            }
            Token::CommentToken(c) => format!("[\"Comment\",{}]", esc(&c)),
            Token::CharacterTokens(c) => format!("[\"Chars\",{}]", esc(&c)),
            Token::NullCharacterToken => "[\"Null\"]".to_string(),
            Token::EOFToken => "[\"EOF\"]".to_string(),
            Token::ParseError(_) => return TokenSinkResult::Continue,
        };
        self.toks.borrow_mut().push(s);
        TokenSinkResult::Continue
    }
    fn adjusted_current_node_present_but_not_in_html_namespace(&self) -> bool {
        self.cdata
    }
}

pub fn state_of(name: &str) -> Option<states::State> {
    Some(match name {
        "Data" => return None,
        "Rcdata" => states::RawData(states::Rcdata),
        "Rawtext" => states::RawData(states::Rawtext),
        "ScriptData" => states::RawData(states::ScriptData),
        "Plaintext" => states::Plaintext,
        _ => panic!("state {name}"),
    })
}

pub fn chunks(input: &str, n: usize) -> Vec<&str> {
    if n == 0 {
        return vec![input];
    }
    let mut out = vec![];
    let mut i = 0;
    while i < input.len() {
        let mut j = (i + n).min(input.len());
        while !input.is_char_boundary(j) {
            j += 1;
        }
        out.push(&input[i..j]);
        i = j;
    }
    out
}

/// Canonical token list text: `[tok,tok,...]`.
pub fn run(input: &str, chunk: usize, state: &str, last: Option<&str>, cdata: bool) -> String {
    format!("[{}]", run_vec(input, chunk, state, last, cdata).join(","))
}

pub fn run_vec(input: &str, chunk: usize, state: &str, last: Option<&str>, cdata: bool) -> Vec<String> {
    let opts = TokenizerOpts {
        initial_state: state_of(state),
        last_start_tag_name: last.map(|s| s.to_string()),
        ..Default::default()
    };
    let tk = Tokenizer::new(Sink { toks: RefCell::new(vec![]), cdata }, opts);
    let q = BufferQueue::default();
    for c in chunks(input, chunk) {
        q.push_back(StrTendril::from_slice(c));
        while let TokenizerResult::Script(_) = tk.feed(&q) {}
    }
    tk.end();
    let v = tk.sink.toks.borrow().clone();
    v
}

pub fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}
