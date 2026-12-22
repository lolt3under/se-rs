use crate::engine::simd::LiteralMatcher;
use anyhow::{Result, anyhow};
use regex_automata::util::captures::Captures;
use regex_automata::util::syntax;
use regex_automata::{Input, PatternID, meta::Regex};
use regex_syntax::hir::{Class, Hir, HirKind, Look};
use std::rc::Rc;

/// Compilation flags parsed from the trailing characters of a pattern
/// (e.g. the `gi` in `s/foo/bar/gi`, or the `i` in `g/foo/i`).
#[derive(Debug, Clone, Copy, Default)]
pub struct Flags {
    /// `i`: Unicode-aware case-insensitive matching.
    pub case_insensitive: bool,
    /// `s`: let `.` match newlines (dot-all).
    pub dot_all: bool,
    /// `g`: apply to every match in a view, not just the first
    /// (only meaningful for `s///`; selectors are always global).
    pub global: bool,
    /// `s///N`: replace starting at the `N`th match (1-based).
    pub occurrence: Option<usize>,
}

#[derive(Clone)]
enum Backend {
    Literal(Rc<LiteralMatcher>),
    Meta(Rc<Regex>),
}

/// A compiled pattern.
///
/// Patterns that denote one exact byte string go to the literal scanner;
/// everything else goes to `regex-automata`'s meta engine.
#[derive(Clone)]
pub struct StructuralRegex {
    backend: Backend,
    line_split: Option<bool>,
    line_bound: bool,
    can_be_empty: bool,
}

/// What to do with a zero-width match at the very end of the text.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AtEnd {
    /// Selectors: the empty string after the last byte is not a record.
    Drop,
    /// Substitution: a real edit site (`s/$/X/` on `abc`), unless the text ends
    /// in a newline, where it would be the phantom line after the terminator.
    DropAfterNewline,
}

impl StructuralRegex {
    pub fn compile_with(pattern: &str, flags: Flags) -> Result<Self> {
        let invalid = |e: String| anyhow!("Invalid regex '{pattern}': {e}");
        let config = syntax::Config::new()
            .case_insensitive(flags.case_insensitive)
            .dot_matches_new_line(flags.dot_all)
            // `^`/`$` anchor to line boundaries, which is what structural
            // selectors want.
            .multi_line(true)
            // Allow `(?-u:\xFF)` so binary data can be matched byte by byte.
            .utf8(false);
        let hir = syntax::parse_with(pattern, &config).map_err(|e| invalid(e.to_string()))?;

        let backend = match hir.kind() {
            HirKind::Literal(literal) => Backend::Literal(Rc::new(LiteralMatcher::new(&literal.0))),
            _ => Backend::Meta(Rc::new(
                Regex::builder()
                    .build_from_hir(&hir)
                    .map_err(|e| invalid(e.to_string()))?,
            )),
        };

        // `.` and `[^\n]` name the same lines unless dot-all is on. Recognizing
        // them by spelling also makes a line a run of bytes up to `\n`, so
        // invalid UTF-8 cannot split a record.
        let line_split = match pattern {
            r".*\n" if !flags.dot_all => Some(true),
            r".*\n?" if !flags.dot_all => Some(false),
            r"[^\n]*\n" => Some(true),
            r"[^\n]*\n?" => Some(false),
            _ => None,
        };

        Ok(Self {
            backend,
            line_split,
            line_bound: is_line_bound(&hir),
            can_be_empty: hir.properties().minimum_len().unwrap_or(0) == 0,
        })
    }

    /// `Some(require_newline)` if the pattern splits text into lines.
    pub fn line_split(&self) -> Option<bool> {
        self.line_split
    }

    /// True when searching a whole buffer finds exactly the matches that
    /// searching each of its lines would: no match can touch a newline, and no
    /// assertion can tell a line edge from a text edge.
    pub fn is_line_bound(&self) -> bool {
        self.line_bound
    }

    /// Leftmost match starting at or after `from`.
    #[inline]
    pub fn find_at(&self, text: &[u8], from: usize) -> Option<(usize, usize)> {
        match &self.backend {
            Backend::Literal(m) => {
                let start = from + m.find(&text[from..])?;
                Some((start, start + m.as_bytes().len()))
            }
            Backend::Meta(re) => {
                let m = re.search(&Input::new(text).range(from..))?;
                Some((m.start(), m.end()))
            }
        }
    }

    /// Whether `text` contains a match other than the phantom empty record
    /// after its final newline.
    #[inline]
    pub fn is_match(&self, text: &[u8]) -> bool {
        match &self.backend {
            Backend::Literal(m) => m.find(text).is_some(),
            Backend::Meta(re) if !self.can_be_empty => re.is_match(text),
            Backend::Meta(_) => {
                !text.is_empty() && self.matches(text, AtEnd::DropAfterNewline).next().is_some()
            }
        }
    }

    /// Resolve a named capture group to its index.
    pub fn group_index(&self, name: &str) -> Option<usize> {
        match &self.backend {
            Backend::Meta(re) => re.group_info().to_index(PatternID::ZERO, name),
            Backend::Literal(_) => None,
        }
    }

    /// Non-overlapping leftmost matches.
    pub fn matches<'r, 't>(&'r self, text: &'t [u8], at_end: AtEnd) -> Matches<'r, 't> {
        Matches {
            re: self,
            text,
            at: 0,
            last_end: None,
            at_end,
            caps: None,
        }
    }

    /// Like [`matches`](Self::matches), also recording capture groups.
    pub fn captures<'r, 't>(&'r self, text: &'t [u8], at_end: AtEnd) -> Matches<'r, 't> {
        let mut matches = self.matches(text, at_end);
        if let Backend::Meta(re) = &self.backend {
            matches.caps = Some(re.create_captures());
        }
        matches
    }
}

/// Iterator over matches; [`group`](Self::group) describes the latest one.
pub struct Matches<'r, 't> {
    re: &'r StructuralRegex,
    text: &'t [u8],
    at: usize,
    last_end: Option<usize>,
    at_end: AtEnd,
    caps: Option<Captures>,
}

impl Matches<'_, '_> {
    /// Continue searching from `at`.
    pub fn seek(&mut self, at: usize) {
        self.at = at;
    }

    /// Span of capture group `i > 0` in the latest match.
    pub fn group(&self, i: usize) -> Option<(usize, usize)> {
        let span = self.caps.as_ref()?.get_group(i)?;
        Some((span.start, span.end))
    }

    #[inline]
    fn search(&mut self) -> Option<(usize, usize)> {
        match (&mut self.caps, &self.re.backend) {
            (Some(caps), Backend::Meta(re)) => {
                re.search_captures(&Input::new(self.text).range(self.at..), caps);
                caps.get_match().map(|m| (m.start(), m.end()))
            }
            _ => self.re.find_at(self.text, self.at),
        }
    }
}

impl Iterator for Matches<'_, '_> {
    type Item = (usize, usize);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        loop {
            if self.at > self.text.len() {
                return None;
            }
            let (start, end) = self.search()?;
            if start < end {
                self.at = end;
                self.last_end = Some(end);
                return Some((start, end));
            }
            // Always step past an empty match so iteration terminates.
            self.at = end + 1;
            if end == self.text.len() {
                let phantom = match self.at_end {
                    AtEnd::Drop => true,
                    AtEnd::DropAfterNewline => self.text.last() == Some(&b'\n'),
                };
                if phantom {
                    return None;
                }
            }
            // An empty match touching the previous match is not a new match:
            // `s/b*/X/g` turns `abc` into `XaXcX`, as sed does.
            if self.last_end == Some(end) {
                continue;
            }
            self.last_end = Some(end);
            return Some((start, end));
        }
    }
}

fn is_line_bound(hir: &Hir) -> bool {
    match hir.kind() {
        HirKind::Empty => true,
        HirKind::Literal(literal) => !literal.0.contains(&b'\n'),
        HirKind::Class(Class::Unicode(class)) => !class
            .ranges()
            .iter()
            .any(|r| r.start() <= '\n' && '\n' <= r.end()),
        HirKind::Class(Class::Bytes(class)) => !class
            .ranges()
            .iter()
            .any(|r| r.start() <= b'\n' && b'\n' <= r.end()),
        HirKind::Look(look) => !matches!(
            look,
            Look::Start | Look::End | Look::StartCRLF | Look::EndCRLF
        ),
        HirKind::Repetition(rep) => is_line_bound(&rep.sub),
        HirKind::Capture(capture) => is_line_bound(&capture.sub),
        HirKind::Concat(subs) | HirKind::Alternation(subs) => subs.iter().all(is_line_bound),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn re(pattern: &str) -> StructuralRegex {
        StructuralRegex::compile_with(pattern, Flags::default()).unwrap()
    }

    #[test]
    fn escaped_punctuation_is_still_a_literal() {
        for pattern in [r"\(\)", r"a\.b", "plain", r"a\/b"] {
            assert!(
                matches!(re(pattern).backend, Backend::Literal(_)),
                "{pattern}"
            );
        }
        assert!(matches!(re("a.b").backend, Backend::Meta(_)));
    }

    #[test]
    fn line_bound_analysis() {
        for pattern in ["foo.*bar", "^$", r"\bword\b", "[a-z]+", "x*", "(a|b){2,}"] {
            assert!(re(pattern).is_line_bound(), "{pattern}");
        }
        for pattern in [
            r"a\nb", "[^x]", r"\s", r"\W", "(?s).", r"\Aa", r"a\z", "a|\n",
        ] {
            assert!(!re(pattern).is_line_bound(), "{pattern}");
        }
    }

    #[test]
    fn empty_matches_never_touch_the_previous_match() {
        let spans = |p: &str, t: &str| {
            re(p)
                .matches(t.as_bytes(), AtEnd::DropAfterNewline)
                .collect::<Vec<_>>()
        };
        assert_eq!(spans("b*", "abc"), [(0, 0), (1, 2), (3, 3)]);
        assert_eq!(spans("x*", "é"), [(0, 0), (2, 2)]); // never splits a code point
        assert_eq!(spans("$", "a\nb\n"), [(1, 1), (3, 3)]);
        assert_eq!(spans("$", ""), [(0, 0)]);
    }
}
