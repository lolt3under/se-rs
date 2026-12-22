//! Pending edits to the source document.
//!
//! Commands never modify the mapped input. They record replacements against
//! source offsets, and [`EditLog::stitch`] writes the result at the end.
//!
//! Almost every program records edits left to right, so the log is a sorted
//! `Vec` until an out-of-order edit arrives, and a `BTreeMap` afterwards. The
//! dense `s///g` case therefore pays for a push, and adversarial orderings
//! still cost `O(log n)` per edit.

use std::collections::BTreeMap;
use std::io::{self, Write};
use std::rc::Rc;

#[derive(Debug, Clone)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub replacement: Rc<[u8]>,
    /// A zero-width edit at the end of a non-empty view. Two adjacent views
    /// share a boundary offset; this says the insertion belongs to the left one.
    pub at_view_end: bool,
}

impl Edit {
    pub fn new(view: (usize, usize), start: usize, end: usize, replacement: Rc<[u8]>) -> Self {
        Self {
            start,
            end,
            replacement,
            at_view_end: start == end && end == view.1 && view.0 < view.1,
        }
    }

    /// Whether this edit was made inside the view `vs..ve`.
    fn belongs_to(&self, vs: usize, ve: usize) -> bool {
        if self.start < vs || self.end > ve {
            return false;
        }
        if self.start == self.end && vs < ve {
            if self.start == vs {
                return !self.at_view_end;
            }
            if self.start == ve {
                return self.at_view_end;
            }
        }
        true
    }
}

enum Store {
    /// Sorted by start, each start at or after the previous end.
    Ordered(Vec<Edit>),
    /// Keyed by `(start, arrival order)`.
    Tree(BTreeMap<(usize, u64), Edit>),
}

pub struct EditLog {
    store: Store,
    arrivals: u64,
}

impl Default for EditLog {
    fn default() -> Self {
        Self {
            store: Store::Ordered(Vec::new()),
            arrivals: 0,
        }
    }
}

impl EditLog {
    pub fn is_empty(&self) -> bool {
        match &self.store {
            Store::Ordered(edits) => edits.is_empty(),
            Store::Tree(edits) => edits.is_empty(),
        }
    }

    pub fn push(&mut self, edit: Edit) {
        if let Store::Ordered(edits) = &mut self.store {
            if edits.last().is_none_or(|last| edit.start >= last.end) {
                edits.push(edit);
                return;
            }
            let ordered = std::mem::take(edits);
            self.arrivals = ordered.len() as u64;
            let tree = ordered
                .into_iter()
                .enumerate()
                .map(|(i, e)| ((e.start, i as u64), e))
                .collect();
            self.store = Store::Tree(tree);
        }
        if let Store::Tree(tree) = &mut self.store {
            tree.insert((edit.start, self.arrivals), edit);
            self.arrivals += 1;
        }
    }

    /// Edits already made inside the view `vs..ve`, in document order.
    pub fn within(&self, vs: usize, ve: usize) -> Vec<Edit> {
        match &self.store {
            Store::Ordered(edits) => {
                // The common case: every earlier edit ends before this view.
                if edits.last().is_none_or(|last| last.end < vs) {
                    return Vec::new();
                }
                let from = edits.partition_point(|e| e.start < vs);
                edits[from..]
                    .iter()
                    .take_while(|e| e.start <= ve)
                    .filter(|e| e.belongs_to(vs, ve))
                    .cloned()
                    .collect()
            }
            Store::Tree(tree) => tree
                .range((vs, 0)..=(ve, u64::MAX))
                .map(|(_, e)| e)
                .filter(|e| e.belongs_to(vs, ve))
                .cloned()
                .collect(),
        }
    }

    /// Replace every edit made inside `vs..ve` with `edits`.
    pub fn replace_within(&mut self, vs: usize, ve: usize, edits: Vec<Edit>) {
        match &mut self.store {
            Store::Ordered(old) => {
                let from = old.partition_point(|e| e.start < vs);
                let tail = old.split_off(from);
                let (inside, outside): (Vec<_>, Vec<_>) =
                    tail.into_iter().partition(|e| e.belongs_to(vs, ve));
                drop(inside);
                let split = outside.partition_point(|e| e.start < vs || e.end <= vs);
                let mut outside = outside;
                let after = outside.split_off(split);
                for edit in outside.into_iter().chain(edits).chain(after) {
                    self.push(edit);
                }
            }
            Store::Tree(tree) => {
                let gone: Vec<_> = tree
                    .range((vs, 0)..=(ve, u64::MAX))
                    .filter(|(_, e)| e.belongs_to(vs, ve))
                    .map(|(k, _)| *k)
                    .collect();
                for key in gone {
                    tree.remove(&key);
                }
                for edit in edits {
                    self.push(edit);
                }
            }
        }
    }

    /// Visit the edits that take effect, in document order. An edit that starts
    /// inside a range already replaced does not.
    pub fn for_each<E>(&self, mut visit: impl FnMut(&Edit) -> Result<(), E>) -> Result<(), E> {
        let mut cursor = 0;
        let mut visit = |edit: &Edit| {
            if edit.start < cursor {
                return Ok(());
            }
            cursor = edit.end;
            visit(edit)
        };
        match &self.store {
            Store::Ordered(edits) => edits.iter().try_for_each(&mut visit),
            Store::Tree(tree) => tree.values().try_for_each(&mut visit),
        }
    }

    /// Write `original` with the edits applied.
    pub fn stitch<W: Write + ?Sized>(&self, original: &[u8], out: &mut W) -> io::Result<()> {
        let mut cursor = 0;
        self.for_each(|edit| {
            out.write_all(&original[cursor..edit.start])?;
            cursor = edit.end;
            out.write_all(&edit.replacement)
        })?;
        out.write_all(&original[cursor..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(view: (usize, usize), start: usize, end: usize, text: &str) -> Edit {
        Edit::new(view, start, end, Rc::from(text.as_bytes()))
    }

    fn stitched(log: EditLog, source: &str) -> String {
        let mut out = Vec::new();
        log.stitch(source.as_bytes(), &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn out_of_order_edits_are_applied_in_document_order() {
        let mut log = EditLog::default();
        log.push(edit((0, 6), 4, 5, "E"));
        log.push(edit((0, 6), 0, 1, "A"));
        log.push(edit((0, 6), 2, 3, "C"));
        assert_eq!(stitched(log, "abcdef"), "AbCdEf");
    }

    #[test]
    fn overlapping_edits_keep_the_leftmost() {
        let mut log = EditLog::default();
        log.push(edit((0, 6), 1, 4, "X"));
        log.push(edit((2, 3), 2, 3, "Y"));
        assert_eq!(stitched(log, "abcdef"), "aXef");
    }

    #[test]
    fn boundary_insertions_belong_to_one_view() {
        let mut log = EditLog::default();
        log.push(edit((0, 1), 1, 1, ";")); // end of the first view
        log.push(edit((1, 2), 1, 1, "<")); // start of the second
        assert_eq!(log.within(0, 1).len(), 1);
        assert_eq!(log.within(1, 2).len(), 1);
        assert_eq!(&*log.within(1, 2)[0].replacement, b"<");
        assert_eq!(log.within(0, 2).len(), 2);
        assert_eq!(stitched(log, "12"), "1;<2");
    }

    #[test]
    fn replace_within_leaves_neighbours_alone() {
        for scramble in [false, true] {
            let mut log = EditLog::default();
            if scramble {
                log.push(edit((8, 9), 8, 9, "I"));
            }
            log.push(edit((0, 3), 1, 2, "B"));
            log.push(edit((3, 6), 4, 5, "E"));
            log.push(edit((6, 9), 7, 8, "H"));
            log.replace_within(3, 6, vec![edit((3, 6), 3, 6, "-")]);
            let want = if scramble { "aBc-gHI" } else { "aBc-gHi" };
            assert_eq!(stitched(log, "abcdefghi"), want);
        }
    }
}
