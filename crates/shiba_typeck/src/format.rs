//! The format template a `format`/`println`/`panic` call carries.

use shiba_ast::{hole_end, Symbol};
use shiba_diag::{codes, Diagnostic, Fix};
use shiba_span::Span;

/// How a hole prints its argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Spec {
    /// `{}`, the argument's `Display`.
    Display,
    /// `{:?}`, the argument's `Debug`.
    Debug,
    /// `{:.N}`, `N` digits after the point.
    Precision(u32),
    /// `{:>N}`, right-aligned in `N` columns.
    Right(u32),
    /// `{:<N}`, left-aligned in `N` columns.
    Left(u32),
    /// `{:0N}`, zero-filled to `N` columns.
    Zero(u32),
    /// `{:b}`, `{:o}`, `{:x}` or `{:X}`, with an optional width.
    Radix {
        /// 2, 8 or 16.
        base: u8,
        /// Whether `{:X}` prints `A`-`F` in upper case.
        upper: bool,
        /// The column count of `{:Nx}`, when one was written.
        width: Option<u32>,
        /// Whether `{:0Nx}` fills with zeros rather than spaces.
        zero: bool,
    },
    /// Any other `std::fmt` spec Rust accepts: fill, alignment, sign, `#`,
    /// `0`, width, precision and type.
    General(Format),
}

/// Where a hole's text sits in its columns.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Align {
    /// Left for text, right for numbers.
    Default,
    Left,
    Center,
    Right,
}

/// A width or precision: written in the template, or an argument's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Count {
    Is(u32),
    /// `{:1$}`, `{:.1$}` or `{:.*}`: the argument at this index, a `usize`.
    Arg(usize),
}

/// The trait-like type letter of a hole.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Display,
    Debug,
    Binary,
    Octal,
    LowerHex,
    UpperHex,
    LowerExp,
    UpperExp,
    /// `{:x?}`: `Debug` with its integers in hex.
    DebugLowerHex,
    DebugUpperHex,
}

/// A full format spec, `{:[[fill]align][+][#][0][width][.precision][type]}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub fill: char,
    pub align: Align,
    pub plus: bool,
    pub alternate: bool,
    pub zero: bool,
    pub width: Option<Count>,
    pub precision: Option<Count>,
    pub kind: Kind,
}

impl Format {
    /// What `Formatter::set_spec` takes as its flags.
    #[must_use]
    pub fn flags(self) -> u32 {
        let align = match self.align {
            Align::Default => 0,
            Align::Left => 1,
            Align::Center => 2,
            Align::Right => 3,
        };
        let (radix, upper, exp) = match self.kind {
            Kind::Display | Kind::Debug => (0, false, false),
            Kind::Binary => (1, false, false),
            Kind::Octal => (2, false, false),
            Kind::LowerHex => (3, false, false),
            Kind::UpperHex => (3, true, false),
            Kind::LowerExp => (0, false, true),
            Kind::UpperExp => (0, true, true),
            Kind::DebugLowerHex => (3, false, false),
            Kind::DebugUpperHex => (3, true, false),
        };
        align
            | u32::from(self.plus) << 2
            | u32::from(self.alternate) << 3
            | u32::from(self.zero) << 4
            | u32::from(self.width.is_some()) << 5
            | u32::from(self.precision.is_some()) << 6
            | radix << 7
            | u32::from(upper) << 9
            | u32::from(exp) << 10
    }
}

impl Spec {
    /// The arguments this hole reads its width and precision from.
    #[must_use]
    pub fn count_args(self) -> Vec<usize> {
        let Spec::General(format) = self else {
            return Vec::new();
        };
        [format.width, format.precision]
            .into_iter()
            .filter_map(|count| match count {
                Some(Count::Arg(index)) => Some(index),
                _ => None,
            })
            .collect()
    }

    /// Whether the hole prints with `Debug` rather than `Display`.
    #[must_use]
    pub fn is_debug(self) -> bool {
        matches!(
            self,
            Spec::Debug
                | Spec::General(Format {
                    kind: Kind::Debug | Kind::DebugLowerHex | Kind::DebugUpperHex,
                    ..
                })
        )
    }

    /// The base the hole prints in and whether it is upper case, when the hole
    /// is not decimal.
    #[must_use]
    pub fn radix(self) -> Option<(u8, bool)> {
        match self {
            Spec::Radix { base, upper, .. } => Some((base, upper)),
            Spec::General(format) => match format.kind {
                Kind::Binary => Some((2, false)),
                Kind::Octal => Some((8, false)),
                Kind::LowerHex => Some((16, false)),
                Kind::UpperHex => Some((16, true)),
                _ => None,
            },
            _ => None,
        }
    }

    /// Whether the hole fills with zeros: `{:08}` or `{:08b}`.
    #[must_use]
    pub fn is_zero_filled(self) -> bool {
        match self {
            Spec::Zero(_) => true,
            Spec::Radix { zero, .. } => zero,
            _ => false,
        }
    }

    /// The column count and whether the hole right-aligns, when it has one.
    #[must_use]
    pub fn columns(self) -> Option<(u32, bool)> {
        match self {
            Spec::Right(width) => Some((width, true)),
            // A number's zeros ignore the side; other text goes left.
            Spec::Left(width) | Spec::Zero(width) => Some((width, false)),
            Spec::Radix { width, .. } => width.map(|count| (count, true)),
            _ => None,
        }
    }
}

/// One piece of a template: literal text, or a hole.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    /// Literal text, with `{{` and `}}` already unescaped.
    Text(Symbol),
    /// A hole, and the index of the argument it prints.
    Hole {
        /// How the argument prints.
        spec: Spec,
        /// Which argument, counting from zero.
        index: usize,
    },
}

/// Parse `template`, whose holes take the arguments in order.
///
/// A malformed template yields the pieces parsed before the fault together
/// with the `E0730` to report, so a call still checks the holes it has.
#[must_use]
pub fn parse_template(template: &str, span: Span) -> (Vec<Piece>, Option<Diagnostic>) {
    if let Some(at) = lone_brace(template) {
        return (Vec::new(), Some(literal_brace(template, span, at, true)));
    }
    let bytes = template.as_bytes();
    let mut pieces = Vec::new();
    let mut text = String::new();
    // The argument the next `{}` takes; `{N}` names its own.
    let mut next = 0;
    let mut at = 0;
    while at < bytes.len() {
        match bytes[at] {
            b'{' if bytes.get(at + 1) == Some(&b'{') => {
                text.push('{');
                at += 2;
            }
            b'}' if bytes.get(at + 1) == Some(&b'}') => {
                text.push('}');
                at += 2;
            }
            b'{' => {
                let rest = &template[at..];
                let Some(end) = hole_end(&rest[1..]).map(|end| end + 1) else {
                    return (
                        finish(pieces, text),
                        Some(literal_brace(template, span, at, true)),
                    );
                };
                // Rust allows space before the `}`.
                let Some((spec, index)) = hole(rest[1..end].trim_end(), &mut next) else {
                    // An expression in a hole.
                    let name = rest[1..end].split(':').next().unwrap_or_default();
                    let body = &rest[1..end];
                    // `{ "k": 1 }`: a brace meant as text, not a hole.
                    let literal =
                        body.starts_with(|c: char| c.is_whitespace() || c == '"' || c == '\'');
                    let spec = name.chars().all(|c| c.is_alphanumeric() || c == '_');
                    let diag = if literal {
                        literal_brace(template, span, at, false)
                    } else if spec {
                        malformed(span)
                    } else {
                        malformed(span).with_extra(
                            "note",
                            "a hole takes a plain name (`{a}`); any other expression goes \
                             after the template: `format(\"{}\", v.len())`",
                        )
                    };
                    return (finish(pieces, text), Some(diag));
                };
                flush(&mut pieces, &mut text);
                pieces.push(Piece::Hole { spec, index });
                at += end + 1;
            }
            b'}' => {
                return (
                    finish(pieces, text),
                    Some(literal_brace(template, span, at, true)),
                )
            }
            _ => {
                let ch = template[at..].chars().next().expect("a char starts here");
                text.push(ch);
                at += ch.len_utf8();
            }
        }
    }
    (finish(pieces, text), None)
}

/// One hole's spec and the argument it prints. `next` counts the arguments
/// `{}` and `.*` take in order.
fn hole(body: &str, next: &mut usize) -> Option<(Spec, usize)> {
    let (position, rest) = match body.find(':') {
        Some(colon) => (&body[..colon], &body[colon..]),
        None => (body, ""),
    };
    let explicit = if position.is_empty() {
        None
    } else {
        Some(count_of(position)? as usize)
    };
    let take = |next: &mut usize| {
        let index = *next;
        *next += 1;
        index
    };
    if let Some(spec) = spec(rest) {
        let index = explicit.unwrap_or_else(|| take(next));
        return Some((spec, index));
    }
    let mut format = general(rest.strip_prefix(':')?)?;
    // `.*` reads the precision from the next argument, then the value.
    if format.precision == Some(Count::Arg(usize::MAX)) {
        format.precision = Some(Count::Arg(take(next)));
    }
    let index = explicit.unwrap_or_else(|| take(next));
    Some((Spec::General(format), index))
}

/// Rust's `format_spec` grammar, without named arguments (the parser turns
/// `width$` into an index).
fn general(text: &str) -> Option<Format> {
    let mut format = Format {
        fill: ' ',
        align: Align::Default,
        plus: false,
        alternate: false,
        zero: false,
        width: None,
        precision: None,
        kind: Kind::Display,
    };
    let align_of = |c: char| match c {
        '<' => Some(Align::Left),
        '^' => Some(Align::Center),
        '>' => Some(Align::Right),
        _ => None,
    };
    let mut chars = text.chars();
    let mut rest = text;
    if let (Some(first), Some(second)) = (chars.next(), chars.next()) {
        if let Some(align) = align_of(second) {
            format.fill = first;
            format.align = align;
            rest = &text[first.len_utf8() + 1..];
        }
    }
    if format.align == Align::Default {
        if let Some(align) = rest.chars().next().and_then(align_of) {
            format.align = align;
            rest = &rest[1..];
        }
    }
    if let Some(after) = rest.strip_prefix('+') {
        format.plus = true;
        rest = after;
    } else if let Some(after) = rest.strip_prefix('-') {
        rest = after;
    }
    if let Some(after) = rest.strip_prefix('#') {
        format.alternate = true;
        rest = after;
    }
    // `0` is the flag unless it is the index of a `0$` width.
    if rest.starts_with('0') && !rest.starts_with("0$") {
        format.zero = true;
        rest = &rest[1..];
    }
    let (width, after) = count(rest);
    format.width = width;
    rest = after;
    if let Some(after) = rest.strip_prefix('.') {
        if let Some(after) = after.strip_prefix('*') {
            format.precision = Some(Count::Arg(usize::MAX));
            rest = after;
        } else {
            let (precision, after) = count(after);
            format.precision = Some(precision?);
            rest = after;
        }
    }
    format.kind = match rest {
        "" => Kind::Display,
        "?" => Kind::Debug,
        "b" => Kind::Binary,
        "o" => Kind::Octal,
        "x" => Kind::LowerHex,
        "X" => Kind::UpperHex,
        "e" => Kind::LowerExp,
        "E" => Kind::UpperExp,
        "x?" => Kind::DebugLowerHex,
        "X?" => Kind::DebugUpperHex,
        _ => return None,
    };
    Some(format)
}

/// A leading `N` or `N$`, and what follows it.
fn count(text: &str) -> (Option<Count>, &str) {
    let digits = text.bytes().take_while(u8::is_ascii_digit).count();
    let Some(value) = count_of(&text[..digits]) else {
        return (None, text);
    };
    match text[digits..].strip_prefix('$') {
        Some(rest) => (Some(Count::Arg(value as usize)), rest),
        None => (Some(Count::Is(value)), &text[digits..]),
    }
}

/// The spec of one hole, `None` when the body is not a form shiba knows.
fn spec(body: &str) -> Option<Spec> {
    if body.is_empty() {
        return Some(Spec::Display);
    }
    let rest = body.strip_prefix(':')?;
    match rest {
        "" => return Some(Spec::Display),
        "?" => return Some(Spec::Debug),
        _ => {}
    }
    // `{:.N}`, `{:>N}` and `{:<N}`: one punctuation mark and a count.
    let mut chars = rest.chars();
    let first = chars.next()?;
    if matches!(first, '.' | '>' | '<') {
        // `{:<05}` is the `0` flag, which the general form reads.
        if first != '.' && chars.as_str().starts_with('0') {
            return None;
        }
        let count = count_of(chars.as_str())?;
        return match first {
            '.' => Some(Spec::Precision(count)),
            '>' => Some(Spec::Right(count)),
            _ => Some(Spec::Left(count)),
        };
    }
    // `{:0N}`, `{:b}` and their kin: an optional zero, a count, a base letter.
    let zero = first == '0';
    let spelled: &str = if zero { chars.as_str() } else { rest };
    let bytes = spelled.as_bytes();
    let mut digits = 0;
    while digits < bytes.len() && bytes[digits].is_ascii_digit() {
        digits += 1;
    }
    let width = if digits == 0 {
        None
    } else {
        Some(count_of(&spelled[..digits])?)
    };
    let kind = &spelled[digits..];
    if kind.is_empty() {
        if !zero {
            return None;
        }
        return Some(Spec::Zero(width?));
    }
    let base = match kind {
        "b" => 2,
        "o" => 8,
        "x" | "X" => 16,
        _ => return None,
    };
    Some(Spec::Radix {
        base,
        upper: kind == "X",
        width,
        zero,
    })
}

/// `text` as a count, when it is one.
fn count_of(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok()
}

/// End the text run, if there is one.
fn flush(pieces: &mut Vec<Piece>, text: &mut String) {
    if !text.is_empty() {
        pieces.push(Piece::Text(Symbol::intern(text)));
        text.clear();
    }
}

fn finish(mut pieces: Vec<Piece>, mut text: String) -> Vec<Piece> {
    flush(&mut pieces, &mut text);
    pieces
}

/// The byte of the first `{` no `}` closes, or `}` no `{` opens.
fn lone_brace(template: &str) -> Option<usize> {
    let bytes = template.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        match (bytes[at], bytes.get(at + 1)) {
            (b'{', Some(b'{')) | (b'}', Some(b'}')) => at += 2,
            (b'{', _) => match hole_end(&template[at + 1..]) {
                Some(end) => at += end + 2,
                None => return Some(at),
            },
            (b'}', _) => return Some(at),
            _ => at += 1,
        }
    }
    None
}

/// `E0730` at the brace at byte `at` of `template`: a literal one is doubled.
/// The literal's own span is used, with no fix, when an escape or a rewrite
/// keeps the template's bytes from lining up with the source.
fn literal_brace(template: &str, span: Span, at: usize, certain: bool) -> Diagnostic {
    let brace = &template[at..=at];
    let message = format!(
        "this format template has a lone `{brace}`: write `{brace}{brace}` for a literal `{brace}` \
         (doubling is the one spelling of a literal brace, as in Rust); a hole is `{{}}`, `{{:?}}` or `{{name:spec}}` as in Rust's `std::fmt`"
    );
    if span.hi - span.lo != template.len() as u32 + 2 {
        // Escapes keep bytes from lining up; the fix rewrites the literal.
        let diag = Diagnostic::error(codes::E0730, span, message);
        return match doubled(template) {
            Some((fixed, positional)) if fixed != template => {
                // A positional hole may then want its argument inlined (W0006).
                let fix = Fix::replace(span, format!("{fixed:?}"));
                diag.with_fix(if positional { fix.likely() } else { fix })
            }
            _ => diag,
        };
    }
    let lo = span.lo + 1 + at as u32;
    let at_brace = Span::new(span.file, lo, lo + 1);
    let fix = Fix::replace(at_brace, format!("{brace}{brace}"));
    Diagnostic::error(codes::E0730, at_brace, message).with_fix(if certain {
        fix
    } else {
        fix.likely()
    })
}

/// How many arguments `template` reads once its lone braces are doubled;
/// `None` when a hole stays malformed.
#[must_use]
pub fn holes_after_doubling(template: &str) -> Option<usize> {
    let (fixed, _) = doubled(template)?;
    // A named hole is an argument the parser inlines once the template is
    // well formed: it is not one of the arguments written, so leave it out.
    let mut plain = String::with_capacity(fixed.len());
    let mut at = 0;
    while at < fixed.len() {
        let rest = &fixed[at..];
        if rest.starts_with("{{") || rest.starts_with("}}") {
            plain.push_str(&rest[..2]);
            at += 2;
        } else if let Some(after) = rest.strip_prefix('{') {
            let end = hole_end(after)?;
            let body = &after[..end];
            let name = body.split(':').next().unwrap_or_default();
            if !name.starts_with(|c: char| c.is_alphabetic() || c == '_') {
                plain.push('{');
                plain.push_str(body);
                plain.push('}');
            }
            at += end + 2;
        } else {
            let ch = rest.chars().next()?;
            plain.push(ch);
            at += ch.len_utf8();
        }
    }
    let (pieces, fault) = parse_template(&plain, Span::DUMMY);
    if fault.is_some() {
        return None;
    }
    let mut holes = 0;
    for piece in &pieces {
        if let Piece::Hole { spec, index } = piece {
            holes = holes.max(index + 1);
            for count in spec.count_args() {
                holes = holes.max(count + 1);
            }
        }
    }
    Some(holes)
}

/// `template` with every brace that opens no hole doubled (`{{`/`}}` is the
/// one spelling of a literal brace), and whether a hole is positional; `None`
/// when a hole stays malformed.
fn doubled(template: &str) -> Option<(String, bool)> {
    let mut positional = false;
    let mut out = String::with_capacity(template.len() + 4);
    let mut at = 0;
    while at < template.len() {
        let rest = &template[at..];
        if rest.starts_with("{{") || rest.starts_with("}}") {
            out.push_str(&rest[..2]);
            at += 2;
        } else if let Some(after) = rest.strip_prefix('{') {
            let body = hole_end(after).map(|end| &after[..end]);
            match body.filter(|body| !body.contains('{')) {
                Some(body)
                    if !body.starts_with(|c: char| c.is_whitespace() || c == '"' || c == '\'') =>
                {
                    let mut next = 0;
                    let name = body.split(':').next().unwrap_or_default();
                    let named = name.starts_with(|c: char| c.is_alphabetic() || c == '_')
                        && name.chars().all(|c| c.is_alphanumeric() || c == '_')
                        && hole(&body[name.len()..], &mut next).is_some();
                    if hole(body, &mut next).is_none() && !named {
                        return None;
                    }
                    positional |= !named;
                    out.push('{');
                    out.push_str(body);
                    out.push('}');
                    at += body.len() + 2;
                }
                _ => {
                    out.push_str("{{");
                    at += 1;
                }
            }
        } else if rest.starts_with('}') {
            out.push_str("}}");
            at += 1;
        } else {
            let ch = rest.chars().next()?;
            out.push(ch);
            at += ch.len_utf8();
        }
    }
    Some((out, positional))
}

fn malformed(span: Span) -> Diagnostic {
    Diagnostic::error(
        codes::E0730,
        span,
        "this format template is malformed; a hole is `{}`, `{:?}` or \
         `{[N]:[[fill]<^>][+][#][0][width][.precision][?bxXoeE]}` as in Rust's `std::fmt`, \
         and `{{` or `}}` is a brace",
    )
}
