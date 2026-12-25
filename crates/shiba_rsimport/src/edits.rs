//! Edits by byte offset in one text.

use std::ops::Range;

/// The edits of one pass over a file.
#[derive(Debug, Default)]
pub struct Edits(Vec<Edit>);

#[derive(Debug)]
struct Edit {
    start: usize,
    /// At one offset: what closes, what opens, what replaces.
    order: u8,
    end: usize,
    text: String,
}

impl Edits {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn push(&mut self, range: Range<usize>, order: u8, text: String) {
        self.0.push(Edit {
            start: range.start,
            order,
            end: range.end,
            text,
        });
    }

    /// Text that belongs to what ends at `at`. The first call comes first.
    pub fn after(&mut self, at: usize, text: impl Into<String>) {
        self.push(at..at, 0, text.into());
    }

    /// Text that belongs to what starts at `at`.
    pub fn before(&mut self, at: usize, text: impl Into<String>) {
        self.push(at..at, 1, text.into());
    }

    pub fn replace(&mut self, range: Range<usize>, text: impl Into<String>) {
        self.push(range, 2, text.into());
    }

    /// Whether something else goes where `at` is.
    pub fn replaces(&self, at: usize) -> bool {
        self.0.iter().any(|edit| edit.start <= at && at < edit.end)
    }

    /// `text` with every edit made. `None` if two overlap.
    pub fn apply(self, text: &str) -> Option<String> {
        Some(self.apply_lines(text)?.0)
    }

    /// The same, and the line of `text` each line of the result comes from.
    pub fn apply_lines(mut self, text: &str) -> Option<(String, Lines)> {
        self.0.sort_by_key(|edit| (edit.start, edit.order));
        let mut out = String::with_capacity(text.len());
        let mut lines = vec![1];
        let mut line = 1;
        let mut keep = |out: &mut String, lines: &mut Vec<usize>, kept: &str| {
            out.push_str(kept);
            for _ in kept.matches('\n') {
                line += 1;
                lines.push(line);
            }
            line
        };
        let mut at = 0;
        for edit in self.0 {
            let line = keep(&mut out, &mut lines, text.get(at..edit.start)?);
            out.push_str(&edit.text);
            lines.extend(edit.text.matches('\n').map(|_| line));
            // The lines it takes away count, but none of the result comes from them.
            let gone = text.get(edit.start..edit.end)?;
            keep(&mut String::new(), &mut Vec::new(), gone);
            at = edit.end;
        }
        keep(&mut out, &mut lines, text.get(at..)?);
        Some((out, Lines(lines)))
    }
}

/// The line each line comes from.
#[derive(Debug, Default)]
pub struct Lines(Vec<usize>);

impl Lines {
    /// Where `line`, counted from 1, was; the same one if nothing changed.
    pub fn before(&self, line: usize) -> usize {
        let at = line.checked_sub(1).and_then(|at| self.0.get(at));
        at.copied().unwrap_or(line)
    }
}

#[cfg(test)]
mod tests {
    use super::Edits;

    #[test]
    fn a_line_is_known_by_where_it_was() {
        let mut edits = Edits::default();
        edits.replace(2..3, "x\ny\nz");
        edits.replace(6..9, "");
        let (text, lines) = edits.apply_lines("a\nb\nc\nd\ne\nf").unwrap();
        assert_eq!(text, "a\nx\ny\nz\nc\n\nf");
        let before: Vec<usize> = (0..=8).map(|line| lines.before(line)).collect();
        assert_eq!(before, [0, 1, 2, 2, 2, 3, 4, 6, 8]);
    }

    #[test]
    fn edits_apply_in_order_whatever_order_they_came_in() {
        let mut edits = Edits::default();
        edits.replace(4..5, "X");
        edits.replace(0..1, "éé");
        assert_eq!(edits.apply("a b c").as_deref(), Some("éé b X"));
    }

    #[test]
    fn at_one_offset_closing_text_comes_before_opening_text() {
        let mut edits = Edits::default();
        edits.before(1, "(");
        edits.after(1, ")");
        edits.after(1, " -");
        edits.replace(1..2, " ");
        assert_eq!(edits.apply("a\nb").as_deref(), Some("a) -( b"));
    }

    #[test]
    fn overlapping_edits_are_refused() {
        let mut edits = Edits::default();
        edits.replace(0..3, "");
        edits.after(2, ")");
        assert_eq!(edits.apply("abcd"), None);
    }
}
