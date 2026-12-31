//! Version numbers and the requirements a manifest writes (SPEC §12.3).
//!
//! A requirement is one or more comparators joined by commas; a caret is the
//! default (`"1.2"` means `^1.2`). A version that carries a pre-release is
//! matched only by a comparator that names one, so a `1.0.0-rc.1` never
//! satisfies `"1"`.

use std::cmp::Ordering;
use std::fmt;

/// A published version: `1.2.3`, or `1.2.3-rc.1` for a pre-release.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    pub major: u64,
    pub minor: u64,
    pub patch: u64,
    /// The dot-separated identifiers after `-`; empty for a release.
    pub pre: Vec<String>,
}

impl Version {
    #[must_use]
    pub fn new(major: u64, minor: u64, patch: u64) -> Version {
        Version {
            major,
            minor,
            patch,
            pre: Vec::new(),
        }
    }

    /// The version `text` writes, when it writes one.
    #[must_use]
    pub fn parse(text: &str) -> Option<Version> {
        partial(text).map(|(version, _)| version)
    }

    /// Whether the version is a pre-release.
    #[must_use]
    pub fn is_pre(&self) -> bool {
        !self.pre.is_empty()
    }
}

/// The version `text` writes, missing parts as 0, and how many of
/// major/minor/patch it gave.
fn partial(text: &str) -> Option<(Version, u8)> {
    // Build metadata (`+sha`) says nothing about which version this is, and
    // may hold a `-`.
    let text = text.trim();
    let is_part = |part: &str| {
        !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    let (text, build) = text.split_once('+').unwrap_or((text, "0"));
    if !build.split('.').all(is_part) {
        return None;
    }
    let (rest, pre) = match text.split_once('-') {
        Some((rest, pre)) => (rest, pre.split('.').map(str::to_string).collect()),
        None => (text, Vec::new()),
    };
    let mut parts = rest.split('.');
    let major = number(parts.next()?)?;
    let minor = parts.next().map(number);
    let patch = parts.next().map(number);
    if parts.next().is_some() {
        return None;
    }
    if !pre.iter().all(|part| is_part(part)) {
        return None;
    }
    let given = 1 + u8::from(minor.is_some()) + u8::from(patch.is_some());
    let version = Version {
        major,
        minor: minor.unwrap_or(Some(0))?,
        patch: patch.unwrap_or(Some(0))?,
        pre,
    };
    Some((version, given))
}

fn number(text: &str) -> Option<u64> {
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

impl fmt::Display for Version {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}.{}.{}", self.major, self.minor, self.patch)?;
        if !self.pre.is_empty() {
            write!(formatter, "-{}", self.pre.join("."))?;
        }
        Ok(())
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let base =
            (self.major, self.minor, self.patch).cmp(&(other.major, other.minor, other.patch));
        if base != Ordering::Equal {
            return base;
        }
        match (self.pre.is_empty(), other.pre.is_empty()) {
            (true, true) => Ordering::Equal,
            // A release outranks every pre-release of the same version.
            (true, false) => Ordering::Greater,
            (false, true) => Ordering::Less,
            (false, false) => compare_pre(&self.pre, &other.pre),
        }
    }
}

/// Dot-separated pre-release identifiers: numeric ones compare as numbers and
/// rank below the alphanumeric ones.
fn compare_pre(left: &[String], right: &[String]) -> Ordering {
    for (a, b) in left.iter().zip(right) {
        let order = match (number(a), number(b)) {
            (Some(a), Some(b)) => a.cmp(&b),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.cmp(b),
        };
        if order != Ordering::Equal {
            return order;
        }
    }
    left.len().cmp(&right.len())
}

/// How a comparator compares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// `^1.2`: the same major, at least `1.2`.
    Caret,
    /// `~1.2`: the same major and minor, at least `1.2`.
    Tilde,
    /// `=1.2.3`.
    Exact,
    Greater,
    GreaterEq,
    Less,
    LessEq,
}

/// One `^1.2`, `=1.2.3` or `>=2` of a requirement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comparator {
    pub op: Op,
    /// The version written, missing parts filled with 0.
    pub version: Version,
    /// How many of major, minor and patch were written (1-3): `=1` spans
    /// every `1.x.y`, as in Cargo.
    pub given: u8,
}

impl Comparator {
    fn matches(&self, version: &Version) -> bool {
        let want = &self.version;
        // The written parts only, for the partial forms.
        let cut = |one: &Version| match self.given {
            1 => (one.major, 0),
            _ => (one.major, one.minor),
        };
        let partial = self.given < 3 && !want.is_pre();
        match self.op {
            Op::Exact if partial => cut(version) == cut(want),
            Op::Exact => version == want,
            Op::Greater if partial => cut(version) > cut(want),
            Op::Greater => version > want,
            Op::GreaterEq => version >= want,
            Op::Less => version < want,
            Op::LessEq if partial => cut(version) <= cut(want),
            Op::LessEq => version <= want,
            Op::Tilde if self.given == 1 => version.major == want.major && version >= want,
            Op::Tilde => {
                version.major == want.major && version.minor == want.minor && version >= want
            }
            // `^0` and `^0.0` span what they leave out.
            Op::Caret if self.given == 1 => version.major == want.major && version >= want,
            Op::Caret if self.given == 2 && want.major == 0 => {
                version.major == 0 && version.minor == want.minor && version >= want
            }
            Op::Caret => match (self.version.major, self.version.minor) {
                // `^0.0.3` names one patch.
                (0, 0) => version == &self.version,
                // `^0.2.3` allows `0.2.x`.
                (0, minor) => {
                    version.major == 0 && version.minor == minor && version >= &self.version
                }
                (major, _) => version.major == major && version >= &self.version,
            },
        }
    }

    fn write(&self, out: &mut String) {
        let op = match self.op {
            Op::Caret => "^",
            Op::Tilde => "~",
            Op::Exact => "=",
            Op::Greater => ">",
            Op::GreaterEq => ">=",
            Op::Less => "<",
            Op::LessEq => "<=",
        };
        out.push_str(op);
        let version = &self.version;
        match self.given {
            _ if version.is_pre() => out.push_str(&version.to_string()),
            1 => out.push_str(&version.major.to_string()),
            2 => out.push_str(&format!("{}.{}", version.major, version.minor)),
            _ => out.push_str(&version.to_string()),
        }
    }
}

/// A version requirement: every comparator has to match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionReq {
    pub comparators: Vec<Comparator>,
}

impl VersionReq {
    /// The requirement `text` writes, when it writes one.
    #[must_use]
    pub fn parse(text: &str) -> Option<VersionReq> {
        let text = text.trim();
        if text.is_empty() || text == "*" {
            return Some(VersionReq {
                comparators: Vec::new(),
            });
        }
        let mut comparators = Vec::new();
        for part in text.split(',') {
            let part = part.trim();
            if part.is_empty() {
                return None;
            }
            let (op, rest) = if let Some(rest) = part.strip_prefix(">=") {
                (Op::GreaterEq, rest)
            } else if let Some(rest) = part.strip_prefix("<=") {
                (Op::LessEq, rest)
            } else if let Some(rest) = part.strip_prefix('>') {
                (Op::Greater, rest)
            } else if let Some(rest) = part.strip_prefix('<') {
                (Op::Less, rest)
            } else if let Some(rest) = part.strip_prefix('=') {
                (Op::Exact, rest)
            } else if let Some(rest) = part.strip_prefix('^') {
                (Op::Caret, rest)
            } else if let Some(rest) = part.strip_prefix('~') {
                (Op::Tilde, rest)
            } else {
                (Op::Caret, part)
            };
            let (version, given) = partial(rest)?;
            comparators.push(Comparator { op, version, given });
        }
        Some(VersionReq { comparators })
    }

    /// Whether `version` satisfies every comparator.
    #[must_use]
    pub fn matches(&self, version: &Version) -> bool {
        if self.comparators.is_empty() {
            return true;
        }
        if version.is_pre()
            && !self.comparators.iter().any(|comparator| {
                comparator.version.is_pre()
                    && comparator.version.major == version.major
                    && comparator.version.minor == version.minor
                    && comparator.version.patch == version.patch
            })
        {
            return false;
        }
        self.comparators
            .iter()
            .all(|comparator| comparator.matches(version))
    }

    /// The major version a resolve starts from: the lowest one a comparator
    /// asks for, ignoring the upper bounds (`<2` rules nothing out below it).
    #[must_use]
    pub fn major(&self) -> Option<u64> {
        self.comparators
            .iter()
            .filter(|one| !matches!(one.op, Op::Less | Op::LessEq))
            .map(|one| one.version.major)
            .min()
    }
}

impl fmt::Display for VersionReq {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.comparators.is_empty() {
            return formatter.write_str("*");
        }
        let mut out = String::new();
        for (index, comparator) in self.comparators.iter().enumerate() {
            if index > 0 {
                out.push_str(", ");
            }
            comparator.write(&mut out);
        }
        formatter.write_str(&out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap_or_else(|| panic!("`{text}` is not a version"))
    }

    fn req(text: &str) -> VersionReq {
        VersionReq::parse(text).unwrap_or_else(|| panic!("`{text}` is not a requirement"))
    }

    #[test]
    fn versions_parse_and_print() {
        assert_eq!(version("1.2.3").to_string(), "1.2.3");
        assert_eq!(version("1").to_string(), "1.0.0");
        assert_eq!(version("1.2").to_string(), "1.2.0");
        assert_eq!(version("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
        assert_eq!(version("1.2.3+build.5").to_string(), "1.2.3");
        assert!(Version::parse("1.2.3.4").is_none());
        assert!(Version::parse("one").is_none());
        assert!(Version::parse("").is_none());
        assert!(Version::parse("1..3").is_none());
        // It becomes a part of paths, scripts and what a terminal shows.
        for part in [
            "",
            ".",
            "a..b",
            "a/b",
            "../a",
            "a\\b",
            "a\nb",
            "\u{1b}[2J",
            "a\"b",
            "$a",
            "a b",
            "a_b",
            "é",
            "a+b",
            "*",
        ] {
            for mark in ["-", "+", "-a.", "+a."] {
                let text = format!("1.2.3{mark}{part}");
                if !matches!((mark, part), ("-" | "-a.", "a+b")) {
                    assert!(Version::parse(&text).is_none(), "{text:?}");
                    assert!(VersionReq::parse(&text).is_none(), "{text:?}");
                }
            }
        }
        for text in ["1.2.3-rc.1", "1.2.3-x-y.0+Ab-1.02", "1.2.3+sha"] {
            assert!(Version::parse(text).is_some(), "{text}");
        }
    }

    #[test]
    fn versions_order_by_number_then_pre_release() {
        assert!(version("1.2.3") < version("1.2.4"));
        assert!(version("1.2.3") < version("1.3.0"));
        assert!(version("2.0.0") > version("1.99.99"));
        // A pre-release ranks below its release.
        assert!(version("1.0.0-rc.1") < version("1.0.0"));
        assert!(version("1.0.0-alpha") < version("1.0.0-beta"));
        assert!(version("1.0.0-rc.2") < version("1.0.0-rc.10"));
        assert!(version("1.0.0-1") < version("1.0.0-alpha"));
        assert!(version("1.0.0-alpha") < version("1.0.0-alpha.1"));
    }

    #[test]
    fn a_caret_allows_the_same_major() {
        let caret = req("1.2");
        assert!(caret.matches(&version("1.2.0")));
        assert!(caret.matches(&version("1.9.9")));
        assert!(!caret.matches(&version("1.1.9")));
        assert!(!caret.matches(&version("2.0.0")));
        // A 0.x caret holds the minor.
        let zero = req("0.2.3");
        assert!(zero.matches(&version("0.2.3")));
        assert!(zero.matches(&version("0.2.9")));
        assert!(!zero.matches(&version("0.3.0")));
        // A 0.0.x caret names one patch.
        let pin = req("0.0.3");
        assert!(pin.matches(&version("0.0.3")));
        assert!(!pin.matches(&version("0.0.4")));
    }

    #[test]
    fn the_other_operators_mean_what_they_say() {
        assert!(req("=1.2.3").matches(&version("1.2.3")));
        assert!(!req("=1.2.3").matches(&version("1.2.4")));
        assert!(req(">=1.2").matches(&version("1.2.0")));
        assert!(req(">=1.2").matches(&version("3.0.0")));
        assert!(!req(">=1.2").matches(&version("1.1.9")));
        assert!(req("<2").matches(&version("1.99.99")));
        assert!(!req("<2").matches(&version("2.0.0")));
        assert!(req("~1.2.3").matches(&version("1.2.9")));
        assert!(!req("~1.2.3").matches(&version("1.3.0")));
        assert!(req(">1.2.3").matches(&version("1.2.4")));
        assert!(req("<=1.2.3").matches(&version("1.2.3")));
    }

    /// `text` matches `yes` and not `no`.
    fn check(text: &str, yes: &[&str], no: &[&str]) {
        let req = req(text);
        for one in yes {
            assert!(req.matches(&version(one)), "`{text}` should match {one}");
        }
        for one in no {
            assert!(
                !req.matches(&version(one)),
                "`{text}` should not match {one}"
            );
        }
    }

    #[test]
    fn a_partial_zero_caret_spans_its_given_parts() {
        check("0", &["0.0.0", "0.0.5", "0.9.9"], &["1.0.0"]);
        check("0.0", &["0.0.0", "0.0.9"], &["0.1.0"]);
    }

    #[test]
    fn a_partial_tilde_spans_the_major() {
        check("~1", &["1.0.0", "1.9.9"], &["0.9.9", "2.0.0"]);
    }

    #[test]
    fn a_partial_exact_spans_what_is_missing() {
        check("=1", &["1.0.0", "1.9.9"], &["0.9.9", "2.0.0"]);
        check("=1.2", &["1.2.0", "1.2.9"], &["1.1.9", "1.3.0"]);
    }

    #[test]
    fn a_partial_greater_skips_the_whole_part() {
        check(">1", &["2.0.0"], &["1.0.0", "1.9.9"]);
        check(">1.2", &["1.3.0", "2.0.0"], &["1.2.0", "1.2.9"]);
    }

    #[test]
    fn a_partial_less_or_equal_includes_the_whole_part() {
        check("<=1.2", &["1.2.0", "1.2.9", "0.1.0"], &["1.3.0"]);
    }

    #[test]
    fn build_metadata_is_not_a_pre_release() {
        let built = version("1.0.0+b-5");
        assert!(!built.is_pre());
        assert_eq!(built, version("1.0.0"));
        assert_eq!(version("1.0.0-rc.1+b-5").pre, ["rc", "1"]);
    }

    #[test]
    fn comparators_join_with_a_comma() {
        let both = req(">=1.2, <1.5");
        assert!(both.matches(&version("1.4.0")));
        assert!(!both.matches(&version("1.5.0")));
        assert_eq!(both.to_string(), ">=1.2, <1.5");
        assert_eq!(req("1.2").to_string(), "^1.2");
        assert_eq!(req("=1.2.3").to_string(), "=1.2.3");
    }

    #[test]
    fn a_pre_release_is_matched_only_by_one() {
        assert!(!req("1.0").matches(&version("1.0.0-rc.1")));
        assert!(!req(">=0.1").matches(&version("1.0.0-rc.1")));
        assert!(req("1.0.0-rc.1").matches(&version("1.0.0-rc.1")));
        // A caret that names a pre-release still takes a later one.
        assert!(req("1.0.0-rc.1").matches(&version("1.0.0-rc.2")));
    }

    #[test]
    fn a_requirement_names_its_major_when_the_comparators_agree() {
        assert_eq!(req("1.2").major(), Some(1));
        assert_eq!(req(">=1.2, <2").major(), Some(1));
        assert_eq!(req(">=1.2, <3").major(), Some(1));
        assert_eq!(req("*").major(), None);
    }
}
