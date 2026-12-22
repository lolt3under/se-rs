//! Structural tree navigation over balanced delimiters `()`, `[]`, `{}`.
//!
//! In the spirit of Rob Pike's structural regular expressions, these treat the
//! file as a *tree* of bracketed regions and let a pipeline move between levels:
//!
//! - **`+` (expand)** replaces each view with the smallest bracketed region that
//!   strictly encloses it — i.e. "select the surrounding block". A view already
//!   at the top level is passed through unchanged.
//! - **`-` (collapse)** descends one level: it replaces each view with the
//!   content *inside* its first balanced bracket pair. A view containing no
//!   bracket is dropped (nothing to descend into).
//!
//! Composing them walks the structure, e.g. `x/foo/ +` selects the block that
//! contains `foo`, and a following `-` steps back into it.
//!
//! Delimiter matching is by nesting depth across all three bracket kinds (the
//! common "folding" behaviour).
//!
//! A single `+` scans outward from its view. Many views would make that
//! quadratic, so once the scans have covered a few times the input length the
//! run builds a [`BracketIndex`] and answers the rest by binary search.

use crate::core::{ByteView, Command, ExecutionContext, Views};
use crate::engine::simd;

const OPENERS: &[u8] = b"([{";
const BRACKETS: &[u8] = b"()[]{}";

/// Build the index once direct scans have read this many times the input.
const SCAN_BUDGET: usize = 4;

#[inline]
fn is_opener(b: u8) -> bool {
    matches!(b, b'(' | b'[' | b'{')
}

#[inline]
fn is_closer(b: u8) -> bool {
    matches!(b, b')' | b']' | b'}')
}

/// Index of the unmatched opener that encloses position `at` (scanning left),
/// or `None` if `at` is already at the top level.
fn enclosing_open(text: &[u8], at: usize) -> Option<usize> {
    let mut depth = 0usize;
    for i in (0..at).rev() {
        if is_closer(text[i]) {
            depth += 1;
        } else if is_opener(text[i]) {
            if depth == 0 {
                return Some(i);
            }
            depth -= 1;
        }
    }
    None
}

/// Index of the first closer at or after `from` that is not matched by an
/// opener at or after `from`.
fn enclosing_close(text: &[u8], from: usize) -> Option<usize> {
    let mut depth = 0usize;
    let mut at = from;
    while let Some(rel) = simd::first_of(BRACKETS, &text[at..]) {
        let i = at + rel;
        if is_opener(text[i]) {
            depth += 1;
        } else if depth == 0 {
            return Some(i);
        } else {
            depth -= 1;
        }
        at = i + 1;
    }
    None
}

/// Precomputed answers to `enclosing_open` and `enclosing_close`.
pub struct BracketIndex {
    /// Offset of every bracket, ascending.
    offsets: Vec<usize>,
    /// Innermost opener still open just after bracket `i`.
    open_after: Vec<Option<u32>>,
    /// First unmatched closer when scanning right from bracket `i`.
    close_from: Vec<Option<u32>>,
}

impl BracketIndex {
    /// `None` if the input has more brackets than the compact index can name.
    fn build(text: &[u8]) -> Option<Self> {
        let mut offsets = Vec::new();
        let mut at = 0;
        while let Some(rel) = simd::first_of(BRACKETS, &text[at..]) {
            offsets.push(at + rel);
            at += rel + 1;
        }
        u32::try_from(offsets.len()).ok()?;

        let mut open = Vec::new();
        let mut open_after = Vec::with_capacity(offsets.len());
        for (i, &offset) in offsets.iter().enumerate() {
            if is_opener(text[offset]) {
                open.push(i as u32);
            } else {
                open.pop();
            }
            open_after.push(open.last().copied());
        }

        let mut close_from: Vec<Option<u32>> = vec![None; offsets.len()];
        for i in (0..offsets.len()).rev() {
            close_from[i] = if is_opener(text[offsets[i]]) {
                // Skip this opener's own closer, then keep looking.
                let own = close_from.get(i + 1).copied().flatten();
                own.and_then(|c| close_from.get(c as usize + 1).copied().flatten())
            } else {
                Some(i as u32)
            };
        }
        Some(Self {
            offsets,
            open_after,
            close_from,
        })
    }

    fn enclosing(&self, start: usize, end: usize) -> Option<(usize, usize)> {
        let before = self
            .offsets
            .partition_point(|&o| o < start)
            .checked_sub(1)?;
        let open = self.open_after[before]?;
        let after = self.offsets.partition_point(|&o| o < end);
        let close = (*self.close_from.get(after)?)?;
        Some((self.offsets[open as usize], self.offsets[close as usize]))
    }
}

fn enclosing(ctx: &ExecutionContext<'_>, start: usize, end: usize) -> Option<(usize, usize)> {
    if let Some(index) = ctx.brackets.get() {
        return index.enclosing(start, end);
    }
    let text = ctx.source;
    let open = enclosing_open(text, start);
    let close = open.and_then(|_| enclosing_close(text, end));

    let scanned = (start - open.unwrap_or(0))
        + open.map_or(0, |_| close.unwrap_or(text.len()).saturating_sub(end));
    let cost = ctx.bracket_scan_cost.get().saturating_add(scanned);
    ctx.bracket_scan_cost.set(cost);
    if cost > text.len().saturating_mul(SCAN_BUDGET) {
        ctx.bracket_scan_cost.set(0);
        if let Some(index) = BracketIndex::build(text) {
            let _ = ctx.brackets.set(index);
        }
    }
    Some((open?, close?))
}

/// `+`: widen each view to the bracketed block enclosing it.
pub struct ExpandCommand;

impl Command for ExpandCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.map_while(move |view| {
            let (start, end) = ctx.require_source(view, "+")?;
            Some(match enclosing(ctx, start, end) {
                Some((open, close)) => ByteView::new(&ctx.source[open..=close]),
                None => view, // already at the top level
            })
        }))
    }
}

/// `-`: descend into each view's first balanced bracket pair.
pub struct CollapseCommand;

impl Command for CollapseCommand {
    fn apply<'a>(&'a self, views: Views<'a>, _ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.filter_map(move |view| {
            let text = view.slice;
            let inside = simd::first_of(OPENERS, text)? + 1;
            // Unbalanced: take the rest of the view.
            let close = enclosing_close(text, inside).unwrap_or(text.len());
            Some(view.part(inside..close))
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::Rng;

    #[test]
    fn index_agrees_with_direct_scans() {
        let mut rng = Rng::new(3);
        for _ in 0..5_000 {
            let text: Vec<u8> = (0..rng.below(24))
                .map(|_| b"([{)]}aa"[rng.below(8)])
                .collect();
            let index = BracketIndex::build(&text).unwrap();
            for start in 0..=text.len() {
                for end in start..=text.len() {
                    let direct = enclosing_open(&text, start).zip(enclosing_close(&text, end));
                    assert_eq!(
                        index.enclosing(start, end),
                        direct,
                        "{start}..{end} in {}",
                        text.escape_ascii()
                    );
                }
            }
        }
    }
}
