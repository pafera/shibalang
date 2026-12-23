enum Token {
    Lit(u8),
    Copy(usize, usize),
}

fn next(seed: &mut i64) -> i64 {
    *seed = (*seed * 1103515245 + 12345) % 2147483648;
    *seed / 65536
}

fn generate(n: usize) -> Vec<u8> {
    let mut seed: i64 = 11;
    let mut data: Vec<u8> = Vec::with_capacity(n);
    while data.len() < n {
        let pos = data.len();
        if pos >= 64 && next(&mut seed) % 3 != 0 {
            let window = if pos < 4096 { pos } else { 4096 };
            let off = next(&mut seed) as usize % window + 1;
            let len = next(&mut seed) as usize % 32 + 3;
            let mut k = 0;
            while k < len && data.len() < n {
                let b = data[data.len() - off];
                data.push(b);
                k += 1;
            }
        } else {
            data.push((next(&mut seed) % 64) as u8);
        }
    }
    data
}

fn compress(data: &Vec<u8>) -> Vec<Token> {
    let n = data.len();
    let mut head: Vec<i64> = vec![-1; 65536];
    let mut tokens: Vec<Token> = Vec::new();
    let mut pos: usize = 0;
    while pos < n {
        let mut best: usize = 0;
        let mut best_off: usize = 0;
        if pos + 3 <= n {
            let h = (data[pos] as usize * 961 + data[pos + 1] as usize * 31 + data[pos + 2] as usize) % 65536;
            let cand = head[h];
            head[h] = pos as i64;
            if cand >= 0 && pos - cand as usize <= 4096 {
                let c = cand as usize;
                let mut len: usize = 0;
                while pos + len < n && len < 258 && data[c + len] == data[pos + len] {
                    len += 1;
                }
                if len >= 3 {
                    best = len;
                    best_off = pos - c;
                }
            }
        }
        if best >= 3 {
            tokens.push(Token::Copy(best_off, best));
            pos += best;
        } else {
            tokens.push(Token::Lit(data[pos]));
            pos += 1;
        }
    }
    tokens
}

fn decompress(tokens: &Vec<Token>, n: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(n);
    for token in tokens.iter() {
        match token {
            Token::Lit(b) => out.push(*b),
            Token::Copy(off, len) => {
                let start = out.len() - *off;
                for k in 0..*len {
                    let b = out[start + k];
                    out.push(b);
                }
            }
        }
    }
    out
}

fn main() {
    let n: usize = 28000000;
    let data = generate(n);
    let tokens = compress(&data);
    let restored = decompress(&tokens, n);
    let mut literals: i64 = 0;
    let mut copied: i64 = 0;
    for token in tokens.iter() {
        match token {
            Token::Lit(_) => literals += 1,
            Token::Copy(_, len) => copied += *len as i64,
        }
    }
    let mut same = restored.len() == data.len();
    let mut checksum: i64 = 0;
    for i in 0..data.len() {
        if i < restored.len() && restored[i] != data[i] {
            same = false;
        }
        checksum = (checksum * 131 + data[i] as i64) % 1000000007;
    }
    println!("tokens {} literals {} copied {} roundtrip {} checksum {}", tokens.len(), literals, copied, same, checksum);
}
