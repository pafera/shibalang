//! A Wadler-style pretty printer: [`Doc`] and [`render`].

use unicode_width::UnicodeWidthStr;

/// Terminal columns `s` takes: CJK 2, combining marks 0.
fn display_width(s: &str) -> usize {
    s.width()
}

/// A document to lay out.
#[derive(Debug, Clone)]
pub enum Doc {
    /// Nothing at all.
    Nil,
    /// Text without a newline.
    Text(String),
    /// A space when the enclosing group fits, a newline otherwise.
    Line,
    /// Nothing when the enclosing group fits, a newline otherwise.
    SoftLine,
    /// A newline that always breaks and forces every enclosing group to break.
    HardLine,
    /// Prints nothing but forces every enclosing group to break.
    BreakParent,
    /// Several documents in sequence.
    Concat(Vec<Doc>),
    /// A document indented by an extra `n` columns.
    Nest(usize, Box<Doc>),
    /// A document laid out flat when it fits in the remaining width.
    Group(Box<Doc>),
    /// A [`Doc::Group`] that counts a whole `where` clause after it, where
    /// other groups count only its first bound: a parameter list.
    Strict(Box<Doc>),
    /// `broken` inside a broken group, `flat` inside a flat one.
    IfBreak { broken: Box<Doc>, flat: Box<Doc> },
    /// Short items joined by `, ` when the enclosing group fits and packed
    /// greedily — as many per line as fit — when it breaks.
    Fill(Vec<String>),
    /// A `where` clause, each predicate its bounds: `, ` and ` + ` join them,
    /// and a line that would overflow breaks after either.
    Where(Vec<Vec<String>>),
}

impl Doc {
    /// The first text printed, on one line.
    pub fn first_text(&self) -> &str {
        match self {
            Doc::Text(text) => text,
            Doc::Concat(parts) => parts
                .iter()
                .map(Doc::first_text)
                .find(|text| !text.is_empty())
                .unwrap_or(""),
            Doc::Nest(_, inner) | Doc::Group(inner) | Doc::Strict(inner) => inner.first_text(),
            Doc::IfBreak { flat, .. } => flat.first_text(),
            Doc::Fill(items) => items.first().map_or("", String::as_str),
            _ => "",
        }
    }
}

pub fn nil() -> Doc {
    Doc::Nil
}

pub fn text(s: impl Into<String>) -> Doc {
    Doc::Text(s.into())
}

pub fn line() -> Doc {
    Doc::Line
}

pub fn softline() -> Doc {
    Doc::SoftLine
}

pub fn hardline() -> Doc {
    Doc::HardLine
}

pub fn break_parent() -> Doc {
    Doc::BreakParent
}

pub fn concat(docs: impl IntoIterator<Item = Doc>) -> Doc {
    Doc::Concat(docs.into_iter().collect())
}

pub fn nest(n: usize, doc: Doc) -> Doc {
    Doc::Nest(n, Box::new(doc))
}

pub fn group(doc: Doc) -> Doc {
    Doc::Group(Box::new(doc))
}

pub fn if_break(broken: Doc, flat: Doc) -> Doc {
    Doc::IfBreak {
        broken: Box::new(broken),
        flat: Box::new(flat),
    }
}

/// Short items packed greedily: `a, b, c` when the group fits, and as many
/// per line as fit when it breaks. Every item but the last carries its comma
/// in either mode; the last one's comes from the caller's `if_break`.
pub fn fill(items: Vec<String>) -> Doc {
    Doc::Fill(items)
}

/// Each bound of a `where` clause with the punctuation that follows it.
fn where_tokens(predicates: &[Vec<String>]) -> impl Iterator<Item = Vec<String>> + '_ {
    predicates.iter().enumerate().map(move |(i, bounds)| {
        let mut tokens: Vec<String> = bounds.iter().map(|b| format!("{b} +")).collect();
        if let Some(last) = tokens.last_mut() {
            last.truncate(last.len() - 2);
            if i + 1 < predicates.len() {
                last.push(',');
            }
        }
        tokens
    })
}

fn where_flat(predicates: &[Vec<String>]) -> String {
    let words: Vec<String> = where_tokens(predicates).flatten().collect();
    words.join(" ")
}

/// The text `doc` prints as on one line, or `None` when it must break.
pub fn flat_text(doc: &Doc) -> Option<String> {
    let mut out = String::new();
    let mut stack = vec![doc];
    while let Some(doc) = stack.pop() {
        match doc {
            Doc::Nil | Doc::BreakParent => return None,
            Doc::Text(s) => out.push_str(s),
            Doc::Line => out.push(' '),
            Doc::SoftLine => {}
            Doc::HardLine => return None,
            Doc::Concat(docs) => {
                for doc in docs.iter().rev() {
                    stack.push(doc);
                }
            }
            Doc::Nest(_, doc) => stack.push(doc),
            Doc::Group(doc) | Doc::Strict(doc) => stack.push(doc),
            Doc::IfBreak { flat, .. } => stack.push(flat),
            Doc::Where(predicates) => out.push_str(&where_flat(predicates)),
            Doc::Fill(items) => {
                for (i, item) in items.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(item);
                }
            }
        }
    }
    Some(out)
}

/// `docs` separated by `sep`.
pub fn join(sep: Doc, docs: impl IntoIterator<Item = Doc>) -> Doc {
    let mut parts = Vec::new();
    for doc in docs {
        if !parts.is_empty() {
            parts.push(sep.clone());
        }
        parts.push(doc);
    }
    Doc::Concat(parts)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Flat,
    Break,
}

/// Renders `doc` to text, breaking lines so that no line exceeds `width`
/// columns where the document allows it.
pub fn render(doc: &Doc, width: usize) -> String {
    let mut out = String::new();
    let mut col = 0usize;
    // Indentation is written lazily, so a blank line carries no trailing spaces.
    let mut pending: Option<usize> = None;
    let mut stack: Vec<(usize, Mode, &Doc)> = vec![(0, Mode::Break, doc)];
    while let Some((indent, mode, doc)) = stack.pop() {
        match doc {
            Doc::Nil => {}
            Doc::Text(s) => {
                if !s.is_empty() {
                    if let Some(n) = pending.take() {
                        push_spaces(&mut out, n);
                    }
                    out.push_str(s);
                    col += display_width(s);
                }
            }
            Doc::Concat(docs) => {
                for doc in docs.iter().rev() {
                    stack.push((indent, mode, doc));
                }
            }
            Doc::Nest(n, doc) => stack.push((indent + n, mode, doc)),
            Doc::Line => match mode {
                Mode::Flat => {
                    if let Some(n) = pending.take() {
                        push_spaces(&mut out, n);
                    }
                    out.push(' ');
                    col += 1;
                }
                Mode::Break => {
                    out.push('\n');
                    pending = Some(indent);
                    col = indent;
                }
            },
            Doc::SoftLine => match mode {
                Mode::Flat => {}
                Mode::Break => {
                    out.push('\n');
                    pending = Some(indent);
                    col = indent;
                }
            },
            Doc::HardLine => {
                out.push('\n');
                pending = Some(indent);
                col = indent;
            }
            Doc::BreakParent => {}
            Doc::Group(inner) | Doc::Strict(inner) => {
                let flat = fits(
                    width as isize - col as isize,
                    &stack,
                    (indent, Mode::Flat, inner),
                    matches!(doc, Doc::Strict(_)),
                );
                let doc = inner;
                let mode = if flat { Mode::Flat } else { Mode::Break };
                stack.push((indent, mode, doc));
            }
            Doc::IfBreak { broken, flat } => {
                let chosen = if mode == Mode::Break { broken } else { flat };
                stack.push((indent, mode, chosen));
            }
            Doc::Where(predicates) => {
                // ` {}` may follow the last bound.
                let count = predicates.len();
                for (i, tokens) in where_tokens(predicates).enumerate() {
                    let tail = if i + 1 == count { 3 } else { 0 };
                    let whole = display_width(&tokens.join(" ")) + tail;
                    for (j, token) in tokens.iter().enumerate() {
                        let mut need = display_width(token);
                        if j + 1 == tokens.len() {
                            need += tail;
                        }
                        // A predicate that fits a line of its own stays whole.
                        if j == 0 && whole + indent <= width {
                            need = whole;
                        }
                        if (i, j) != (0, 0) {
                            if mode == Mode::Break && col + 1 + need > width {
                                out.push('\n');
                                pending = Some(indent);
                                col = indent;
                            } else {
                                out.push(' ');
                                col += 1;
                            }
                        }
                        if let Some(n) = pending.take() {
                            push_spaces(&mut out, n);
                        }
                        out.push_str(token);
                        col += display_width(token);
                    }
                }
            }
            Doc::Fill(items) => {
                for (i, item) in items.iter().enumerate() {
                    let width_of = display_width(item);
                    // A space when the item and its comma still fit, a newline
                    // otherwise; a flat group keeps them all on one line.
                    if i > 0 {
                        if mode == Mode::Break && col + 1 + width_of + 1 > width {
                            out.push('\n');
                            pending = Some(indent);
                            col = indent;
                        } else {
                            if let Some(n) = pending.take() {
                                push_spaces(&mut out, n);
                            }
                            out.push(' ');
                            col += 1;
                        }
                    }
                    if let Some(n) = pending.take() {
                        push_spaces(&mut out, n);
                    }
                    out.push_str(item);
                    col += width_of;
                    if i + 1 < items.len() {
                        out.push(',');
                        col += 1;
                    }
                }
            }
        }
    }
    out
}

fn push_spaces(out: &mut String, n: usize) {
    out.extend(std::iter::repeat_n(' ', n));
}

/// True when `first` followed by the pending `rest` fits in `width` columns
/// before the next line break.
fn fits(
    width: isize,
    rest: &[(usize, Mode, &Doc)],
    first: (usize, Mode, &Doc),
    strict: bool,
) -> bool {
    let mut width = width;
    let mut stack: Vec<(usize, Mode, &Doc)> = Vec::with_capacity(rest.len() + 1);
    stack.extend_from_slice(rest);
    stack.push(first);
    while let Some((indent, mode, doc)) = stack.pop() {
        if width < 0 {
            return false;
        }
        match doc {
            Doc::Nil => {}
            Doc::Text(s) => width -= display_width(s) as isize,
            Doc::Concat(docs) => {
                for doc in docs.iter().rev() {
                    stack.push((indent, mode, doc));
                }
            }
            Doc::Nest(n, doc) => stack.push((indent + n, mode, doc)),
            Doc::Line => match mode {
                Mode::Flat => width -= 1,
                Mode::Break => return true,
            },
            Doc::SoftLine => match mode {
                Mode::Flat => {}
                Mode::Break => return true,
            },
            Doc::HardLine => return mode == Mode::Break,
            Doc::BreakParent => {
                if mode == Mode::Flat {
                    return false;
                }
            }
            // Groups after the first may still break, so they inherit the mode.
            Doc::Group(doc) | Doc::Strict(doc) => stack.push((indent, mode, doc)),
            Doc::IfBreak { flat, .. } => stack.push((indent, mode, flat)),
            Doc::Where(predicates) => {
                if !strict && mode == Mode::Break {
                    let mut tokens = where_tokens(predicates).flatten();
                    let first = tokens.next().map_or(0, |token| display_width(&token));
                    // A lone bound shares its line with ` {`.
                    let tail = if tokens.next().is_none() { 2 } else { 0 };
                    return width >= (first + tail) as isize;
                }
                width -= display_width(&where_flat(predicates)) as isize;
            }
            Doc::Fill(items) => {
                for (i, item) in items.iter().enumerate() {
                    width -= display_width(item) as isize;
                    if i + 1 < items.len() {
                        width -= 2;
                    }
                }
            }
        }
    }
    width >= 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_that_fits_stays_on_one_line() {
        let doc = group(concat([
            text("["),
            nest(
                4,
                concat([
                    softline(),
                    join(concat([text(","), line()]), [text("a"), text("b")]),
                ]),
            ),
            softline(),
            text("]"),
        ]));
        assert_eq!(render(&doc, 80), "[a, b]");
    }

    #[test]
    fn a_group_that_does_not_fit_breaks_and_indents() {
        let doc = group(concat([
            text("["),
            nest(
                4,
                concat([
                    softline(),
                    join(concat([text(","), line()]), [text("aaaa"), text("bbbb")]),
                ]),
            ),
            softline(),
            text("]"),
        ]));
        assert_eq!(render(&doc, 8), "[\n    aaaa,\n    bbbb\n]");
    }

    #[test]
    fn a_hard_line_forces_the_group_to_break() {
        let doc = group(concat([text("a"), hardline(), text("b")]));
        assert_eq!(render(&doc, 80), "a\nb");
    }

    #[test]
    fn a_blank_line_carries_no_indentation() {
        let doc = concat([
            text("{"),
            nest(4, concat([hardline(), text("x"), hardline()])),
            hardline(),
            text("}"),
        ]);
        assert_eq!(render(&doc, 80), "{\n    x\n\n}");
    }

    #[test]
    fn if_break_picks_the_branch_of_the_enclosing_group() {
        let doc = group(concat([
            text("["),
            nest(
                4,
                concat([softline(), text("a"), if_break(text(","), nil())]),
            ),
            softline(),
            text("]"),
        ]));
        assert_eq!(render(&doc, 80), "[a]");
        assert_eq!(render(&doc, 2), "[\n    a,\n]");
    }
}
