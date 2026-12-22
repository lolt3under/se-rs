//! Exact-byte scanning.
//!
//! Substring search is `memchr::memmem`, which picks a rare byte of the needle
//! to scan for and uses AVX2/SSE2 or NEON where available. The small-set scan
//! (used by bracket navigation) has a NEON loop here and a table fallback.

#[cfg(target_arch = "aarch64")]
use std::arch::aarch64::*;

use memchr::memmem::Finder;

pub use memchr::{memchr, memrchr};

/// A precompiled exact literal.
#[derive(Clone, Debug)]
pub struct LiteralMatcher {
    finder: Finder<'static>,
}

impl LiteralMatcher {
    pub fn new(literal: &[u8]) -> Self {
        Self {
            finder: Finder::new(literal).into_owned(),
        }
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        self.finder.needle()
    }

    /// First occurrence of the literal in `haystack`.
    #[inline]
    pub fn find(&self, haystack: &[u8]) -> Option<usize> {
        self.finder.find(haystack)
    }
}

/// First byte equal to any member of `set`.
#[inline]
pub fn first_of(set: &[u8], haystack: &[u8]) -> Option<usize> {
    if set.is_empty() {
        return None;
    }
    #[cfg(target_arch = "aarch64")]
    if set.len() <= 8 && std::arch::is_aarch64_feature_detected!("neon") {
        // SAFETY: NEON was just detected and `set` fits the eight splats.
        return unsafe { first_of_neon(set, haystack) };
    }
    first_of_table(set, haystack)
}

fn first_of_table(set: &[u8], haystack: &[u8]) -> Option<usize> {
    let mut member = [false; 256];
    for &b in set {
        member[b as usize] = true;
    }
    haystack.iter().position(|&b| member[b as usize])
}

/// # Safety
/// The CPU must support NEON and `set.len()` must be in `1..=8`. Vector loads
/// happen only while 16 bytes remain, so every read is inside `haystack`.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
// Rust 1.85 needs the block below; from 1.87 these intrinsics are safe here.
#[allow(unused_unsafe)]
unsafe fn first_of_neon(set: &[u8], haystack: &[u8]) -> Option<usize> {
    let mut at = 0;
    // SAFETY: the caller guarantees NEON, and each load happens only while
    // `at + 16 <= len`, so all 16 bytes are readable.
    unsafe {
        let mut targets = [vdupq_n_u8(0); 8];
        for (target, &b) in targets.iter_mut().zip(set) {
            *target = vdupq_n_u8(b);
        }
        let targets = &targets[..set.len()];
        while at + 16 <= haystack.len() {
            let chunk = vld1q_u8(haystack.as_ptr().add(at));
            let mut hit = vceqq_u8(chunk, targets[0]);
            for &target in &targets[1..] {
                hit = vorrq_u8(hit, vceqq_u8(chunk, target));
            }
            if vmaxvq_u8(hit) != 0 {
                break;
            }
            at += 16;
        }
    }
    haystack[at..]
        .iter()
        .position(|b| set.contains(b))
        .map(|i| at + i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Rng;

    fn find(needle: &str, hay: &str) -> Option<usize> {
        LiteralMatcher::new(needle.as_bytes()).find(hay.as_bytes())
    }

    #[test]
    fn literal_search() {
        assert_eq!(find("c", "abcdef"), Some(2));
        assert_eq!(find("z", "abcdef"), None);
        assert_eq!(find("ef", "abcdef"), Some(4));
        assert_eq!(find("abcdefg", "abc"), None);
        assert_eq!(find("aab", "aaaaaab"), Some(4));
        let hay = format!("{}needle{}", "x".repeat(40), "y".repeat(40));
        assert_eq!(find("needle", &hay), Some(40));
    }

    /// Every alignment and length around the 16-byte block size, against a
    /// byte-at-a-time oracle.
    #[test]
    fn scanners_agree_with_naive_oracle() {
        let mut rng = Rng::new(1);
        for _ in 0..20_000 {
            let hay: Vec<u8> = (0..rng.below(70))
                .map(|_| b'a' + rng.below(6) as u8)
                .collect();
            let skip = rng.below(hay.len() + 1);
            let hay = &hay[skip..];
            let set: Vec<u8> = (0..rng.below(9))
                .map(|_| b'a' + rng.below(9) as u8)
                .collect();
            let naive = hay.iter().position(|b| set.contains(b));
            assert_eq!(first_of(&set, hay), naive, "{set:?} in {hay:?}");
            assert_eq!(first_of_table(&set, hay), naive);

            let needle: Vec<u8> = (0..1 + rng.below(4))
                .map(|_| b'a' + rng.below(3) as u8)
                .collect();
            let naive = hay.windows(needle.len()).position(|w| w == needle);
            assert_eq!(LiteralMatcher::new(&needle).find(hay), naive);
        }
    }
}
