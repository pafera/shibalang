//! A fixed-width bit set over move paths or locals.
//!
//! The set is split into chunks of [`CHUNK_BITS`], held in a persistent tree
//! of fan-out [`FAN`]. A subtree (or chunk) that is all zeros or all ones
//! takes no storage and the rest is shared until written, so copying a set
//! costs one step, a write copies one path, and a union or comparison skips
//! what both sides share: dataflow records a state at every point, and a
//! body with many paths has many points.

use std::rc::Rc;

const CHUNK_WORDS: usize = 32;
const CHUNK_BITS: usize = CHUNK_WORDS * 64;
const FAN: usize = 8;

/// A subtree of chunks, or one chunk at the bottom level. Canonical: never
/// a `Word`, `Mixed` or `Inner` whose members are all zeros or all ones, and
/// children past the end of the set are `Zeros`, so equal sets compare equal.
#[derive(Clone, Debug, Default)]
pub(crate) enum Node {
    #[default]
    Zeros,
    Ones,
    /// A chunk of one word, kept inline.
    Word(u64),
    Mixed(Rc<[u64]>),
    Inner(Rc<[Node; FAN]>),
}

impl PartialEq for Node {
    fn eq(&self, other: &Node) -> bool {
        match (self, other) {
            (Node::Zeros, Node::Zeros) | (Node::Ones, Node::Ones) => true,
            (Node::Word(a), Node::Word(b)) => a == b,
            (Node::Mixed(a), Node::Mixed(b)) => Rc::ptr_eq(a, b) || a == b,
            (Node::Inner(a), Node::Inner(b)) => {
                crate::tally(1);
                Rc::ptr_eq(a, b) || a == b
            }
            _ => false,
        }
    }
}

impl Eq for Node {}

/// A set of indices below a fixed width.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct BitSet {
    len: usize,
    /// Levels of `Inner` above the chunks.
    depth: u32,
    root: Node,
}

impl BitSet {
    /// An empty set with room for `bits` members.
    pub(crate) fn new(bits: usize) -> BitSet {
        let chunks = bits.div_ceil(CHUNK_BITS).max(1);
        let mut depth = 0;
        let mut span = 1;
        while span < chunks {
            span *= FAN;
            depth += 1;
        }
        BitSet {
            len: bits,
            depth,
            root: Node::Zeros,
        }
    }

    /// Whether the set has no members.
    pub(crate) fn is_empty(&self) -> bool {
        matches!(self.root, Node::Zeros)
    }

    /// Every member, in increasing order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.row().iter()
    }

    /// Add `index`, answering whether the set changed.
    pub(crate) fn insert(&mut self, index: u32) -> bool {
        self.set(index, true)
    }

    /// Remove `index`, answering whether the set changed.
    pub(crate) fn remove(&mut self, index: u32) -> bool {
        self.set(index, false)
    }

    /// Whether `index` is a member.
    pub(crate) fn contains(&self, index: u32) -> bool {
        self.row().contains(index)
    }

    /// Add every member of `other`, answering whether this set changed.
    pub(crate) fn union(&mut self, other: &BitSet) -> bool {
        let len = self.len;
        union_in(&mut self.root, &other.root, self.depth, 0, len)
    }

    /// Remove every member that is not in `other`.
    pub(crate) fn intersect(&mut self, other: &BitSet) {
        let len = self.len;
        intersect_in(&mut self.root, &other.root, self.depth, 0, len);
    }

    /// The set as a read-only view.
    pub(crate) fn row(&self) -> BitRow<'_> {
        BitRow { set: self }
    }

    fn set(&mut self, index: u32, value: bool) -> bool {
        let index = index as usize;
        // Check first: a write copies the path to the bit.
        if index >= self.len || self.contains(index as u32) == value {
            return false;
        }
        set_in(&mut self.root, self.depth, 0, index, value, self.len)
    }
}

/// How many chunks a node `level` levels above the chunks spans.
fn span(level: u32) -> usize {
    FAN.pow(level)
}

/// Set bit `index` to `value` in `node`, the subtree `level` levels up whose
/// first chunk is `base`.
fn set_in(node: &mut Node, level: u32, base: usize, index: usize, value: bool, len: usize) -> bool {
    crate::tally(1);
    if level == 0 {
        return set_chunk(node, index, value, chunk_bits(len, base));
    }
    match node {
        Node::Zeros if !value => return false,
        Node::Ones if value => return false,
        Node::Zeros | Node::Ones => {
            let full = matches!(node, Node::Ones);
            let below = span(level - 1);
            *node = Node::Inner(Rc::new(std::array::from_fn(|at| {
                if full && (base + at * below) * CHUNK_BITS < len {
                    Node::Ones
                } else {
                    Node::Zeros
                }
            })));
        }
        _ => {}
    }
    let Node::Inner(children) = node else {
        unreachable!("a chunk above the bottom level");
    };
    let below = span(level - 1);
    let at = (index / CHUNK_BITS - base) / below;
    let children = Rc::make_mut(children);
    let child = &mut children[at];
    if !set_in(child, level - 1, base + at * below, index, value, len) {
        return false;
    }
    if matches!(child, Node::Zeros | Node::Ones) {
        normalize(node, level, base, len);
    }
    true
}

/// Set bit `index` of a chunk of `bits` bits.
fn set_chunk(chunk: &mut Node, index: usize, value: bool, bits: usize) -> bool {
    let (word, mask) = split(index % CHUNK_BITS);
    if let Node::Mixed(words) = chunk {
        if let Some(words) = Rc::get_mut(words) {
            // Not shared: write in place.
            let old = words[word];
            words[word] = if value { old | mask } else { old & !mask };
            if old == words[word] {
                return false;
            }
            let ones: usize = words.iter().map(|word| word.count_ones() as usize).sum();
            if ones == 0 {
                *chunk = Node::Zeros;
            } else if ones == bits {
                *chunk = Node::Ones;
            }
            return true;
        }
    }
    let had = match chunk {
        Node::Zeros => false,
        Node::Ones => true,
        Node::Word(bits) => *bits & mask != 0,
        Node::Mixed(words) => words[word] & mask != 0,
        Node::Inner(_) => unreachable!("a subtree at the bottom level"),
    };
    if had == value {
        return false;
    }
    if bits <= 64 {
        // One word: no allocation.
        let full = u64::MAX >> (64 - bits);
        let old = match chunk {
            Node::Ones => full,
            Node::Word(word) => *word,
            Node::Mixed(words) => words[0],
            _ => 0,
        };
        *chunk = match if value { old | mask } else { old & !mask } {
            0 => Node::Zeros,
            new if new == full => Node::Ones,
            new => Node::Word(new),
        };
        return true;
    }
    let mut words = words_of(chunk, bits);
    if value {
        words[word] |= mask;
    } else {
        words[word] &= !mask;
    }
    *chunk = normalized(&words, bits);
    true
}

/// Collapse an `Inner` whose children within the set are all zeros or all
/// ones.
fn normalize(node: &mut Node, level: u32, base: usize, len: usize) {
    let Node::Inner(children) = node else {
        return;
    };
    let below = span(level - 1);
    let inside = children
        .iter()
        .enumerate()
        .filter(|(at, _)| (base + at * below) * CHUNK_BITS < len)
        .map(|(_, child)| child);
    let mut zeros = true;
    let mut ones = true;
    for child in inside {
        zeros &= matches!(child, Node::Zeros);
        ones &= matches!(child, Node::Ones);
    }
    if zeros {
        *node = Node::Zeros;
    } else if ones {
        *node = Node::Ones;
    }
}

/// Add the members of `theirs` to `mine`, answering whether it changed.
fn union_in(mine: &mut Node, theirs: &Node, level: u32, base: usize, len: usize) -> bool {
    crate::tally(1);
    match (&*mine, theirs) {
        (_, Node::Zeros) | (Node::Ones, _) => return false,
        (Node::Inner(a), Node::Inner(b)) if Rc::ptr_eq(a, b) => return false,
        (Node::Mixed(a), Node::Mixed(b)) if Rc::ptr_eq(a, b) => return false,
        (Node::Zeros, _) | (_, Node::Ones) => {
            *mine = theirs.clone();
            return true;
        }
        _ => {}
    }
    if level == 0 {
        let next = union_chunk(mine, theirs, chunk_bits(len, base));
        if next == *mine {
            return false;
        }
        *mine = next;
        return true;
    }
    let (Node::Inner(a), Node::Inner(b)) = (&*mine, theirs) else {
        unreachable!("a chunk above the bottom level");
    };
    let below = span(level - 1);
    let mut out: Option<[Node; FAN]> = None;
    for at in 0..FAN {
        let mut child = a[at].clone();
        if union_in(&mut child, &b[at], level - 1, base + at * below, len) {
            out.get_or_insert_with(|| (**a).clone())[at] = child;
        }
    }
    let Some(children) = out else {
        return false;
    };
    let uniform = children
        .iter()
        .all(|child| matches!(child, Node::Zeros | Node::Ones));
    *mine = Node::Inner(Rc::new(children));
    if uniform {
        normalize(mine, level, base, len);
    }
    true
}

/// Keep the members of `mine` that `theirs` has, answering whether it changed.
fn intersect_in(mine: &mut Node, theirs: &Node, level: u32, base: usize, len: usize) -> bool {
    crate::tally(1);
    match (&*mine, theirs) {
        (Node::Zeros, _) | (_, Node::Ones) => return false,
        (Node::Inner(a), Node::Inner(b)) if Rc::ptr_eq(a, b) => return false,
        (Node::Mixed(a), Node::Mixed(b)) if Rc::ptr_eq(a, b) => return false,
        (Node::Ones, _) | (_, Node::Zeros) => {
            *mine = theirs.clone();
            return true;
        }
        _ => {}
    }
    if level == 0 {
        let bits = chunk_bits(len, base);
        let mut words = words_of(mine, bits);
        for (word, theirs) in words.iter_mut().zip(words_of(theirs, bits)) {
            *word &= theirs;
        }
        let next = normalized(&words, bits);
        let changed = next != *mine;
        *mine = next;
        return changed;
    }
    let (Node::Inner(a), Node::Inner(b)) = (&*mine, theirs) else {
        unreachable!("a chunk above the bottom level");
    };
    let below = span(level - 1);
    let mut out: Option<[Node; FAN]> = None;
    for at in 0..FAN {
        let mut child = a[at].clone();
        if intersect_in(&mut child, &b[at], level - 1, base + at * below, len) {
            out.get_or_insert_with(|| (**a).clone())[at] = child;
        }
    }
    let Some(children) = out else {
        return false;
    };
    *mine = Node::Inner(Rc::new(children));
    normalize(mine, level, base, len);
    true
}

/// The union of two chunks of `bits` bits.
fn union_chunk(a: &Node, b: &Node, bits: usize) -> Node {
    let mut words = words_of(a, bits);
    for (word, theirs) in words.iter_mut().zip(words_of(b, bits)) {
        *word |= theirs;
    }
    normalized(&words, bits)
}

/// A set stored elsewhere, read-only: a [`BitSet`] or a recorded copy.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BitRow<'a> {
    set: &'a BitSet,
}

impl<'a> BitRow<'a> {
    /// The set, to change.
    pub(crate) fn to_set(self) -> BitSet {
        self.set.clone()
    }

    /// Whether `index` is a member.
    pub(crate) fn contains(self, index: u32) -> bool {
        let index = index as usize;
        if index >= self.set.len {
            return false;
        }
        let chunk = index / CHUNK_BITS;
        let mut node = &self.set.root;
        let mut level = self.set.depth;
        loop {
            let (word, mask) = split(index % CHUNK_BITS);
            match node {
                Node::Zeros => return false,
                Node::Ones => return true,
                Node::Word(bits) => return bits & mask != 0,
                Node::Mixed(words) => return words[word] & mask != 0,
                Node::Inner(children) => {
                    level -= 1;
                    node = &children[(chunk / span(level)) % FAN];
                }
            }
        }
    }

    /// Every member, in increasing order.
    pub(crate) fn iter(self) -> Iter<'a> {
        Iter {
            len: self.set.len,
            stack: vec![(&self.set.root, self.set.depth, 0)],
            words: Vec::new(),
            word: 0,
            start: 0,
            run: 0..0,
        }
    }
}

/// The members of a set, walking its tree.
pub(crate) struct Iter<'a> {
    len: usize,
    /// Subtrees still to visit, the next on top: `(node, level, base)`.
    stack: Vec<(&'a Node, u32, usize)>,
    /// The chunk being read, and the next word of it.
    words: Vec<u64>,
    word: usize,
    start: u32,
    /// An all-ones subtree being read.
    run: std::ops::Range<usize>,
}

impl Iterator for Iter<'_> {
    type Item = u32;

    fn next(&mut self) -> Option<u32> {
        loop {
            if let Some(index) = self.run.next() {
                return Some(index as u32);
            }
            while let Some(word) = self.words.get_mut(self.word) {
                if *word != 0 {
                    let bit = word.trailing_zeros();
                    *word &= *word - 1;
                    return Some(self.start + self.word as u32 * 64 + bit);
                }
                self.word += 1;
            }
            let (node, level, base) = self.stack.pop()?;
            match node {
                Node::Zeros => {}
                Node::Inner(children) => {
                    let below = span(level - 1);
                    for (at, child) in children.iter().enumerate().rev() {
                        if !matches!(child, Node::Zeros) {
                            self.stack.push((child, level - 1, base + at * below));
                        }
                    }
                }
                Node::Ones if level > 0 => {
                    let end = ((base + span(level)) * CHUNK_BITS).min(self.len);
                    self.run = base * CHUNK_BITS..end;
                }
                chunk => {
                    self.words = words_of(chunk, chunk_bits(self.len, base));
                    self.word = 0;
                    self.start = (base * CHUNK_BITS) as u32;
                }
            }
        }
    }
}

/// How many bits chunk `at` of a set of `len` bits holds.
fn chunk_bits(len: usize, at: usize) -> usize {
    len.saturating_sub(at * CHUNK_BITS).min(CHUNK_BITS)
}

/// The words of a chunk of `bits` bits.
fn words_of(chunk: &Node, bits: usize) -> Vec<u64> {
    let count = bits.div_ceil(64).max(1);
    match chunk {
        Node::Ones => (0..count)
            .map(|index| {
                let left = bits - index * 64;
                if left >= 64 {
                    u64::MAX
                } else {
                    (1u64 << left) - 1
                }
            })
            .collect(),
        Node::Word(word) => vec![*word],
        Node::Mixed(words) => words.to_vec(),
        Node::Zeros | Node::Inner(_) => vec![0; count],
    }
}

/// The chunk `words` spell, in its canonical form.
fn normalized(words: &[u64], bits: usize) -> Node {
    let ones: usize = words.iter().map(|word| word.count_ones() as usize).sum();
    if ones == 0 {
        Node::Zeros
    } else if ones == bits {
        Node::Ones
    } else if let [word] = words {
        Node::Word(*word)
    } else {
        Node::Mixed(words.into())
    }
}

fn split(index: usize) -> (usize, u64) {
    (index / 64, 1u64 << (index % 64))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_stay_canonical_across_inserts_and_unions() {
        let bits = CHUNK_BITS * 2 + 70;
        let mut set = BitSet::new(bits);
        for index in 0..bits as u32 {
            assert!(set.insert(index));
        }
        assert_eq!(set.root, Node::Ones);
        assert!(!set.insert(5));
        assert!(set.remove(CHUNK_BITS as u32 + 3));
        assert!(!set.contains(CHUNK_BITS as u32 + 3));
        assert_eq!(set.iter().count(), bits - 1);
        let mut other = BitSet::new(bits);
        other.insert(CHUNK_BITS as u32 + 3);
        assert!(set.union(&other));
        assert!(!set.union(&other));
        let mut full = BitSet::new(bits);
        for index in (0..bits as u32).rev() {
            full.insert(index);
        }
        assert_eq!(set, full);
        assert!(!set.contains(bits as u32));
        assert!(BitSet::new(0).is_empty());
    }

    #[test]
    fn a_deep_set_matches_a_plain_one() {
        // Three levels of chunks.
        let bits = CHUNK_BITS * FAN * FAN + 100;
        let mut set = BitSet::new(bits);
        let mut plain = vec![false; bits];
        let mut seed = 7u64;
        for round in 0..4000 {
            seed = seed
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let index = (seed >> 20) as usize % bits;
            let value = round % 3 != 0;
            assert_eq!(set.set(index as u32, value), plain[index] != value);
            plain[index] = value;
        }
        let copy = set.clone();
        let mut other = BitSet::new(bits);
        for index in (0..bits).step_by(CHUNK_BITS / 2) {
            other.insert(index as u32);
            plain[index] = true;
        }
        let run = CHUNK_BITS * 40..CHUNK_BITS * 60;
        for (index, member) in plain.iter_mut().enumerate().take(run.end).skip(run.start) {
            other.insert(index as u32);
            *member = true;
        }
        assert!(set.union(&other));
        let members: Vec<u32> = set.iter().collect();
        let expected: Vec<u32> = (0..bits as u32).filter(|&i| plain[i as usize]).collect();
        assert_eq!(members, expected);
        assert_ne!(copy, set);
        for index in 0..bits as u32 {
            set.insert(index);
        }
        assert_eq!(set.root, Node::Ones);
        let mut rebuilt = BitSet::new(bits);
        rebuilt.union(&set);
        assert_eq!(rebuilt, set);
    }
}
