//! Levenshtein-bounded substring matching for `~k/pattern/`.
//!
//! The matcher splits the pattern into `k + 1` pieces and searches each piece
//! exactly. Any substring within `k` edits must contain at least one undamaged
//! piece, so a view with no exact piece is rejected without further work.
//!
//! Patterns up to 64 bytes are confirmed with Myers' bit-parallel algorithm
//! (one word operation per text byte). Longer ones use the classic dynamic
//! program in `O(pattern * text)` time and `O(pattern)` memory.

use crate::engine::simd::LiteralMatcher;

/// A literal pattern, maximum edit distance, and its exact prefilter pieces.
pub struct FuzzyMatcher {
    pattern: Vec<u8>,
    k: usize,
    pieces: Vec<LiteralMatcher>,
    /// For each byte value, the pattern positions holding it (patterns <= 64).
    positions: Option<Box<[u64; 256]>>,
}

impl FuzzyMatcher {
    pub fn new(pattern: &[u8], k: usize) -> Self {
        let m = pattern.len();
        // Pieces are only useful (and the pigeonhole only holds) when k < m.
        let pieces = if k < m {
            split_pieces(pattern, k + 1)
        } else {
            Vec::new()
        };
        let positions = (1..=64).contains(&m).then(|| {
            let mut table = Box::new([0u64; 256]);
            for (i, &b) in pattern.iter().enumerate() {
                table[b as usize] |= 1 << i;
            }
            table
        });
        Self {
            pattern: pattern.to_vec(),
            k,
            pieces,
            positions,
        }
    }

    /// True if `text` contains a substring within edit distance `k` of the
    /// pattern.
    #[inline]
    pub fn is_match(&self, text: &[u8]) -> bool {
        // Deleting the whole pattern costs `m`, so `k >= m` matches anything.
        if self.k >= self.pattern.len() {
            return true;
        }
        if !self.pieces.iter().any(|p| p.find(text).is_some()) {
            return false;
        }
        match &self.positions {
            Some(positions) => within_k_bits(positions, self.pattern.len(), text, self.k),
            None => within_k(&self.pattern, text, self.k),
        }
    }
}

/// Partition `pattern` into `parts` contiguous, non-empty pieces (caller
/// guarantees `parts <= pattern.len()`).
fn split_pieces(pattern: &[u8], parts: usize) -> Vec<LiteralMatcher> {
    let base = pattern.len() / parts;
    let rem = pattern.len() % parts;
    let mut pieces = Vec::with_capacity(parts);
    let mut start = 0;
    for i in 0..parts {
        let len = base + usize::from(i < rem);
        pieces.push(LiteralMatcher::new(&pattern[start..start + len]));
        start += len;
    }
    pieces
}

/// Myers (1999), as an approximate substring search. `vp`/`vn` hold the
/// positive and negative vertical deltas of the current DP column; `score` is
/// its last cell. Shifting zero into `hp` is what lets a match start anywhere.
fn within_k_bits(positions: &[u64; 256], m: usize, text: &[u8], k: usize) -> bool {
    let last = 1u64 << (m - 1);
    let (mut vp, mut vn) = (u64::MAX, 0u64);
    let mut score = m;
    for &byte in text {
        let eq = positions[byte as usize];
        let xv = eq | vn;
        let xh = ((eq & vp).wrapping_add(vp) ^ vp) | eq;
        let hp = vn | !(xh | vp);
        let hn = vp & xh;
        if hp & last != 0 {
            score += 1;
        } else if hn & last != 0 {
            score -= 1;
        }
        if score <= k {
            return true;
        }
        let hp = hp << 1;
        let hn = hn << 1;
        vp = hn | !(xv | hp);
        vn = hp & xv;
    }
    false
}

/// Approximate-substring DP: true iff some substring of `text` is within
/// Levenshtein distance `k` of `pattern`.
///
/// `D[i][j]` is the min edits to align `pattern[..i]` against a substring of
/// `text` *ending* at `j`. Row 0 is all zeros (the match may start anywhere);
/// column 0 is `i`. A match exists iff `D[m][j] <= k` for some `j`.
fn within_k(pattern: &[u8], text: &[u8], k: usize) -> bool {
    let m = pattern.len();
    let mut prev: Vec<usize> = (0..=m).collect();
    let mut cur = vec![0usize; m + 1];

    for &tc in text {
        cur[0] = 0;
        for i in 1..=m {
            let sub = prev[i - 1] + usize::from(pattern[i - 1] != tc);
            let del = prev[i] + 1;
            let ins = cur[i - 1] + 1;
            cur[i] = sub.min(del).min(ins);
        }
        if cur[m] <= k {
            return true;
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Rng;

    fn m(pat: &str, k: usize, text: &str) -> bool {
        FuzzyMatcher::new(pat.as_bytes(), k).is_match(text.as_bytes())
    }

    #[test]
    fn edit_kinds() {
        assert!(m("hello", 0, "well hello there"));
        assert!(!m("hello", 0, "well helo there"));
        assert!(m("hello", 1, "say helXo"));
        assert!(m("hello", 1, "helo"));
        assert!(m("hello", 1, "helllo"));
        assert!(!m("hello", 1, "hel"));
        assert!(m("kitten", 2, "saw a sittin bird"));
        assert!(!m("kitten", 1, "sittin"));
    }

    #[test]
    fn k_ge_len_matches_anything() {
        assert!(m("ab", 2, "zzz"));
        assert!(m("", 0, "anything"));
        assert!(m("ab", usize::MAX, ""));
    }

    #[test]
    fn bit_parallel_agrees_with_dynamic_program() {
        let mut rng = Rng::new(2);
        for _ in 0..30_000 {
            // Cover both short patterns and the 64-bit word boundary.
            let len = if rng.below(4) == 0 {
                60 + rng.below(9)
            } else {
                1 + rng.below(8)
            };
            let pattern: Vec<u8> = (0..len).map(|_| b'a' + rng.below(3) as u8).collect();
            let mut text: Vec<u8> = (0..rng.below(12))
                .map(|_| b'a' + rng.below(4) as u8)
                .collect();
            if rng.below(2) == 0 {
                let mut damaged = pattern.clone();
                for _ in 0..rng.below(4) {
                    let at = rng.below(damaged.len());
                    damaged[at] = b'z';
                }
                text.extend(damaged);
            }
            let k = rng.below(len);
            assert_eq!(
                FuzzyMatcher::new(&pattern, k).is_match(&text),
                within_k(&pattern, &text, k),
                "~{k}/{}/ on {}",
                pattern.escape_ascii(),
                text.escape_ascii()
            );
        }
    }
}
