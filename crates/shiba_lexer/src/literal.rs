//! Decoding of literal token text into values.

use crate::{FloatSuffix, IntSuffix};

/// True for the name of any primitive type.
#[must_use]
pub fn is_primitive_name(name: &str) -> bool {
    matches!(
        name,
        "i8" | "i16"
            | "i32"
            | "i64"
            | "i128"
            | "isize"
            | "u8"
            | "u16"
            | "u32"
            | "u64"
            | "u128"
            | "usize"
            | "f32"
            | "f64"
            | "bool"
            | "char"
            | "str"
    )
}

/// Split an integer literal into its digits and its suffix.
fn split_int_suffix(text: &str) -> (&str, &str) {
    let bytes = text.as_bytes();
    let mut i = 0;
    let hex = text.starts_with("0x") || text.starts_with("0X");
    let bin = text.starts_with("0b") || text.starts_with("0B");
    let oct = text.starts_with("0o") || text.starts_with("0O");
    if hex || bin || oct {
        i = 2;
    }
    while i < bytes.len() {
        let b = bytes[i];
        let digit = if hex {
            b.is_ascii_hexdigit()
        } else if bin {
            b == b'0' || b == b'1'
        } else if oct {
            (b'0'..=b'7').contains(&b)
        } else {
            b.is_ascii_digit()
        };
        if !digit && b != b'_' {
            break;
        }
        i += 1;
    }
    text.split_at(i)
}

/// Parse an integer literal token, returning the value and its suffix.
#[must_use]
pub fn parse_int(text: &str) -> Option<(u128, Option<IntSuffix>)> {
    if text.starts_with("b'") {
        return Some((u128::from(decode_byte(text)?), Some(IntSuffix::U8)));
    }
    // A plain decimal of up to 38 digits, the common case, fits `u128`.
    if (1..=38).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit()) {
        let value = text
            .bytes()
            .fold(0u128, |n, b| n * 10 + u128::from(b - b'0'));
        return Some((value, None));
    }
    let (body, suffix) = split_int_suffix(text);
    let suffix = if suffix.is_empty() {
        None
    } else {
        Some(IntSuffix::from_name(suffix)?)
    };
    // Most literals have no `_`, so they are not copied.
    let cleaned: std::borrow::Cow<str> = if body.contains('_') {
        body.replace('_', "").into()
    } else {
        body.into()
    };
    let (radix, digits) = if let Some(rest) = cleaned
        .strip_prefix("0x")
        .or_else(|| cleaned.strip_prefix("0X"))
    {
        (16, rest)
    } else if let Some(rest) = cleaned
        .strip_prefix("0b")
        .or_else(|| cleaned.strip_prefix("0B"))
    {
        (2, rest)
    } else if let Some(rest) = cleaned
        .strip_prefix("0o")
        .or_else(|| cleaned.strip_prefix("0O"))
    {
        (8, rest)
    } else {
        (10, &*cleaned)
    };
    let value = u128::from_str_radix(digits, radix).ok()?;
    Some((value, suffix))
}

fn split_float_suffix(text: &str) -> (&str, &str) {
    let bytes = text.as_bytes();
    let mut i = 0;
    let take_digits = |mut i: usize| {
        while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'_') {
            i += 1;
        }
        i
    };
    i = take_digits(i);
    if i < bytes.len() && bytes[i] == b'.' {
        i = take_digits(i + 1);
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut j = i + 1;
        if j < bytes.len() && (bytes[j] == b'+' || bytes[j] == b'-') {
            j += 1;
        }
        if j < bytes.len() && bytes[j].is_ascii_digit() {
            i = take_digits(j);
        }
    }
    text.split_at(i)
}

/// Parse a float literal token, returning the value and its suffix.
#[must_use]
pub fn parse_float(text: &str) -> Option<(f64, Option<FloatSuffix>)> {
    let (body, suffix) = split_float_suffix(text);
    let suffix = if suffix.is_empty() {
        None
    } else {
        Some(FloatSuffix::from_name(suffix)?)
    };
    // Most literals have no `_`, so they are not copied.
    let cleaned: std::borrow::Cow<str> = if body.contains('_') {
        body.replace('_', "").into()
    } else {
        body.into()
    };
    let value: f64 = cleaned.parse().ok()?;
    Some((value, suffix))
}

/// Skip the whitespace a `\`-newline string continuation swallows.
fn skip_continuation(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while matches!(chars.peek(), Some(' ' | '\t' | '\r' | '\n')) {
        chars.next();
    }
}

/// Decode the escapes of a literal body (no quotes) into bytes. In a byte
/// literal `\xNN` is the byte NN; elsewhere it must be ASCII.
fn decode_body(body: &str, byte: bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(body.len());
    let mut utf8 = [0u8; 4];
    let mut chars = body.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\\' {
            out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
            continue;
        }
        match chars.next()? {
            'n' => out.push(b'\n'),
            't' => out.push(b'\t'),
            'r' => out.push(b'\r'),
            '\n' => skip_continuation(&mut chars),
            '\r' if chars.peek() == Some(&'\n') => {
                chars.next();
                skip_continuation(&mut chars);
            }
            '\\' => out.push(b'\\'),
            '"' => out.push(b'"'),
            '\'' => out.push(b'\''),
            '0' => out.push(0),
            'x' => {
                let hi = chars.next()?;
                let lo = chars.next()?;
                let hex = [hi, lo].iter().collect::<String>();
                let value = u8::from_str_radix(&hex, 16).ok()?;
                if !byte && value > 0x7f {
                    return None;
                }
                out.push(value);
            }
            'u' => {
                if chars.next()? != '{' {
                    return None;
                }
                let mut hex = String::new();
                loop {
                    match chars.next()? {
                        '}' => break,
                        c => hex.push(c),
                    }
                }
                let ch = char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?;
                out.extend_from_slice(ch.encode_utf8(&mut utf8).as_bytes());
            }
            _ => return None,
        }
    }
    Some(out)
}

/// Decode the escapes of a string body (no surrounding quotes).
#[must_use]
pub fn decode_escapes(body: &str) -> Option<String> {
    String::from_utf8(decode_body(body, false)?).ok()
}

/// Decode a `b"…"` token into its bytes.
#[must_use]
pub fn decode_bytes(text: &str) -> Option<Vec<u8>> {
    let inner = text.strip_prefix("b\"")?.strip_suffix('"')?;
    decode_body(inner, true)
}

/// Decode a `b'…'` token into its byte: one ASCII character or one escape.
#[must_use]
pub fn decode_byte(text: &str) -> Option<u8> {
    let inner = text.strip_prefix("b'")?.strip_suffix('\'')?;
    let bytes = if inner.starts_with('\\') {
        decode_body(inner, true)?
    } else if inner.is_ascii() && inner != "'" {
        inner.as_bytes().to_vec()
    } else {
        return None;
    };
    match bytes[..] {
        [byte] => Some(byte),
        _ => None,
    }
}

/// Decode a string or raw string token into its contents.
#[must_use]
pub fn decode_string(text: &str) -> Option<String> {
    if let Some(rest) = text.strip_prefix('r') {
        let hashes = rest.chars().take_while(|c| *c == '#').count();
        let open = 1 + hashes + 1;
        let close = 1 + hashes;
        return text
            .get(open..text.len().checked_sub(close)?)
            .map(std::string::ToString::to_string);
    }
    let inner = text.strip_prefix('"')?.strip_suffix('"')?;
    decode_escapes(inner)
}

/// Decode a char literal token into its character.
#[must_use]
pub fn decode_char(text: &str) -> Option<char> {
    let inner = text.strip_prefix('\'')?.strip_suffix('\'')?;
    if inner.starts_with('\\') {
        let decoded = decode_escapes(inner)?;
        let mut chars = decoded.chars();
        let ch = chars.next()?;
        return if chars.next().is_none() {
            Some(ch)
        } else {
            None
        };
    }
    let mut chars = inner.chars();
    let ch = chars.next()?;
    if chars.next().is_none() {
        Some(ch)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers() {
        assert_eq!(parse_int("42"), Some((42, None)));
        assert_eq!(parse_int("1_000"), Some((1000, None)));
        assert_eq!(parse_int("0xff"), Some((255, None)));
        assert_eq!(parse_int("0b1010"), Some((10, None)));
        assert_eq!(parse_int("0o77"), Some((63, None)));
        assert_eq!(parse_int("1u8"), Some((1, Some(IntSuffix::U8))));
        assert_eq!(parse_int("0xffu8"), Some((255, Some(IntSuffix::U8))));
        assert_eq!(parse_int("0i64"), Some((0, Some(IntSuffix::I64))));
        assert_eq!(parse_int("12zz"), None);
    }

    #[test]
    fn floats() {
        assert_eq!(parse_float("1.5"), Some((1.5, None)));
        assert_eq!(parse_float("1e10"), Some((1e10, None)));
        assert_eq!(parse_float("1.5e-3"), Some((1.5e-3, None)));
        assert_eq!(parse_float("1.5f32"), Some((1.5, Some(FloatSuffix::F32))));
        assert_eq!(parse_float("1f64"), Some((1.0, Some(FloatSuffix::F64))));
    }

    #[test]
    fn strings() {
        assert_eq!(decode_string("\"hi\"").as_deref(), Some("hi"));
        assert_eq!(decode_string("\"a\\nb\"").as_deref(), Some("a\nb"));
        assert_eq!(
            decode_string("\"\\u{1F600}\"").as_deref(),
            Some("\u{1F600}")
        );
        assert_eq!(decode_string("r#\"a\"b\"#").as_deref(), Some("a\"b"));
        assert_eq!(decode_bytes("b\"xy\"").as_deref(), Some(&b"xy"[..]));
        assert_eq!(
            decode_bytes("b\"\\x1f\\x8b\\xff\"").as_deref(),
            Some(&[0x1f, 0x8b, 0xff][..])
        );
        assert_eq!(decode_string("\"\\x7f\"").as_deref(), Some("\x7f"));
        assert_eq!(decode_string("\"\\x80\""), None);
        assert_eq!(parse_int("b'.'"), Some((46, Some(IntSuffix::U8))));
        assert_eq!(parse_int("b'\\n'"), Some((10, Some(IntSuffix::U8))));
        assert_eq!(parse_int("b'\\xff'"), Some((255, Some(IntSuffix::U8))));
        assert_eq!(parse_int("b'\\''"), Some((39, Some(IntSuffix::U8))));
        assert_eq!(parse_int("b'é'"), None);
        assert_eq!(parse_int("b'ab'"), None);
        assert_eq!(decode_string("\"\\q\""), None);
    }

    #[test]
    fn chars() {
        assert_eq!(decode_char("'a'"), Some('a'));
        assert_eq!(decode_char("'\\n'"), Some('\n'));
        assert_eq!(decode_char("'\\u{41}'"), Some('A'));
        assert_eq!(decode_char("'ab'"), None);
    }

    #[test]
    fn primitive_names() {
        assert!(is_primitive_name("u8"));
        assert!(is_primitive_name("str"));
        assert!(!is_primitive_name("Foo"));
    }
}
