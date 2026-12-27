//! Edits by byte offset in one text.

use std::collections::BTreeMap;
use std::ops::Range;

use crate::expand::moved;

/// The edits of one pass over a file.
#[derive(Debug, Default)]
pub struct Edits(Vec<Edit>);

#[derive(Debug, Clone)]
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

    pub fn taken(&self) -> Taken {
        let mut taken = Taken::default();
        for edit in &self.0 {
            taken.add(&(edit.start..edit.end));
        }
        taken
    }

    /// The line of `text` that each line is from, once every edit is made; `None` if they
    /// stay as they are.
    pub fn lines(&self, text: &str) -> Option<Vec<usize>> {
        let breaks = |text: &str| text.matches('\n').count();
        let same = |edit: &Edit| {
            text.get(edit.start..edit.end)
                .is_none_or(|old| breaks(old) == breaks(&edit.text))
        };
        if self.0.iter().all(same) {
            return None;
        }
        let mut edits = self.0.clone();
        edits.sort_by_key(|edit| (edit.start, edit.order));
        let spans: Vec<_> = (edits.into_iter())
            .map(|edit| (edit.start..edit.end, edit.text))
            .collect();
        let lines: Vec<usize> = (1..=breaks(text) + 1).collect();
        Some(moved(text, &lines, &spans))
    }

    /// Those that are not in one of `gone`.
    pub fn outside(&self, gone: &[Range<usize>]) -> Edits {
        let is_in = |edit: &Edit| {
            (gone.iter()).any(|gone| gone.start <= edit.start && edit.end <= gone.end)
        };
        Edits(self.0.iter().filter(|edit| !is_in(edit)).cloned().collect())
    }

    /// The part `place` of `text` with every edit made, all of which are in it.
    pub fn apply_in(mut self, text: &str, place: &Range<usize>) -> Option<String> {
        for edit in &mut self.0 {
            edit.start = edit.start.checked_sub(place.start)?;
            edit.end -= place.start;
        }
        self.apply(text.get(place.clone())?)
    }

    /// `text` with every edit made. `None` if two overlap.
    pub fn apply(mut self, text: &str) -> Option<String> {
        self.0.sort_by_key(|edit| (edit.start, edit.order));
        let mut out = String::with_capacity(text.len());
        let mut at = 0;
        for edit in self.0 {
            out.push_str(text.get(at..edit.start)?);
            out.push_str(&edit.text);
            at = edit.end;
        }
        out.push_str(text.get(at..)?);
        Some(out)
    }
}

/// Places that are edited, by where they start.
#[derive(Debug, Default)]
pub struct Taken(BTreeMap<usize, usize>);

impl Taken {
    pub fn add(&mut self, range: &Range<usize>) {
        let end = self.0.entry(range.start).or_default();
        *end = range.end.max(*end);
    }

    /// Whether none of them has a part of `range`, or is a place inside it.
    pub fn is_free(&self, range: &Range<usize>) -> bool {
        let mut inside = self.0.range(range.start..range.end);
        let before = self.0.range(..range.start).next_back();
        !inside.any(|(&start, &end)| start > range.start || end > range.start)
            && before.is_none_or(|(_, &end)| end <= range.start)
    }
}

#[cfg(test)]
mod tests {
    use super::Edits;

    #[test]
    fn a_place_is_free_beside_an_edit_and_not_around_one() {
        let mut edits = Edits::default();
        edits.replace(4..6, "");
        edits.before(8, "(");
        let taken = edits.taken();
        for free in [0..4, 6..8, 8..9] {
            assert!(taken.is_free(&free), "{free:?}");
        }
        for not in [3..5, 5..6, 4..6, 0..9, 7..9] {
            assert!(!taken.is_free(&not), "{not:?}");
        }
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
