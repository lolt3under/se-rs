//! Unified diffs built from an edit list.
//!
//! The edits say exactly which lines changed, so no comparison of the two
//! texts is needed and the cost is proportional to the edits plus one scan for
//! line numbers.

use crate::core::EditLog;
use memchr::{memchr, memchr_iter, memrchr};
use std::convert::Infallible;

const CONTEXT: usize = 3;

/// A run of whole lines `start..end` replaced by `new`.
struct Block {
    start: usize,
    end: usize,
    new: Vec<u8>,
}

/// Append a unified diff of `edits` applied to `text`, or nothing if they
/// change nothing.
pub fn unified(name: &[u8], text: &[u8], edits: &EditLog, out: &mut Vec<u8>) {
    let blocks = changed_lines(text, edits);
    if blocks.is_empty() {
        return;
    }
    out.extend_from_slice(b"--- ");
    file_name(b"a/", name, out);
    out.extend_from_slice(b"+++ ");
    file_name(b"b/", name, out);

    // Line numbers are counted forward from the previous hunk.
    let (mut at, mut old_line) = (0, 1);
    let mut line_shift = 0isize;
    let mut rest = blocks.as_slice();
    while let Some(first) = rest.first() {
        let start = lines_before(text, first.start, CONTEXT);
        let mut count = 1;
        let mut end = lines_after(text, first.end, CONTEXT);
        while let Some(next) = rest.get(count) {
            if lines_before(text, next.start, CONTEXT) > end {
                break;
            }
            end = lines_after(text, next.end, CONTEXT);
            count += 1;
        }
        let (hunk, later) = rest.split_at(count);
        rest = later;

        old_line += memchr_iter(b'\n', &text[at..start]).count();
        at = start;
        let old_count = line_count(&text[start..end]);
        let shift: isize = hunk
            .iter()
            .map(|b| line_count(&b.new) as isize - line_count(&text[b.start..b.end]) as isize)
            .sum();
        let new_count = old_count.saturating_add_signed(shift);
        // An empty side is numbered by the line before it.
        let old_start = old_line - usize::from(old_count == 0);
        let new_start = old_line.saturating_add_signed(line_shift) - usize::from(new_count == 0);
        line_shift += shift;
        out.extend_from_slice(
            format!("@@ -{old_start},{old_count} +{new_start},{new_count} @@\n").as_bytes(),
        );

        let mut from = start;
        for block in hunk {
            lines(b' ', &text[from..block.start], out);
            lines(b'-', &text[block.start..block.end], out);
            lines(b'+', &block.new, out);
            from = block.end;
        }
        lines(b' ', &text[from..end], out);
    }
}

/// Widen the edits to whole lines and drop lines they leave as they were.
fn changed_lines(text: &[u8], edits: &EditLog) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    // Source offset up to which the last block's new text is complete.
    let mut copied = 0;
    let Ok(()) = edits.for_each(|edit| {
        if text[edit.start..edit.end] == *edit.replacement {
            return Ok::<_, Infallible>(());
        }
        match blocks.last_mut() {
            // Still on the last line of the previous block, in the old text or,
            // at the end of the document, in the new one.
            Some(last)
                if line_start(text, edit.start) < last.end
                    || (copied == edit.start
                        && !last.new.is_empty()
                        && !last.new.ends_with(b"\n")) =>
            {
                last.new.extend_from_slice(&text[copied..edit.start]);
            }
            last => {
                if let Some(last) = last {
                    last.new.extend_from_slice(&text[copied..last.end]);
                }
                let start = line_start(text, edit.start);
                blocks.push(Block {
                    start,
                    end: start,
                    new: text[start..edit.start].to_vec(),
                });
            }
        }
        let block = blocks.last_mut().expect("pushed above");
        block.new.extend_from_slice(&edit.replacement);
        copied = edit.end;
        // The line after the edit is untouched if both texts break before it.
        let clean = line_start(text, edit.end) == edit.end
            && (block.new.is_empty() || block.new.ends_with(b"\n"));
        let end = if clean {
            edit.end
        } else {
            line_end(text, edit.end)
        };
        block.end = block.end.max(end);
        Ok(())
    });
    if let Some(last) = blocks.last_mut() {
        last.new.extend_from_slice(&text[copied..last.end]);
    }
    for block in &mut blocks {
        trim(text, block);
    }
    blocks.retain(|b| b.start < b.end || !b.new.is_empty());
    blocks
}

/// Remove equal lines from both ends of a block.
fn trim(text: &[u8], block: &mut Block) {
    let old = &text[block.start..block.end];
    let new = &block.new;
    let mut head = 0;
    while head < old.len() && head < new.len() {
        let line = &old[head..line_end(old, head)];
        if line != &new[head..line_end(new, head)] {
            break;
        }
        head += line.len();
    }
    let (mut old_end, mut new_end) = (old.len(), new.len());
    while old_end > head && new_end > head {
        let line = &old[line_start(old, old_end - 1)..old_end];
        if line != &new[line_start(new, new_end - 1)..new_end] {
            break;
        }
        old_end -= line.len();
        new_end -= line.len();
    }
    block.new.truncate(new_end);
    block.new.drain(..head);
    block.end = block.start + old_end;
    block.start += head;
}

fn line_start(text: &[u8], at: usize) -> usize {
    memrchr(b'\n', &text[..at]).map_or(0, |n| n + 1)
}

fn line_end(text: &[u8], at: usize) -> usize {
    memchr(b'\n', &text[at..]).map_or(text.len(), |n| at + n + 1)
}

fn lines_before(text: &[u8], mut at: usize, count: usize) -> usize {
    for _ in 0..count {
        if at == 0 {
            break;
        }
        at = line_start(text, at - 1);
    }
    at
}

fn lines_after(text: &[u8], mut at: usize, count: usize) -> usize {
    for _ in 0..count {
        at = line_end(text, at);
    }
    at
}

fn line_count(text: &[u8]) -> usize {
    memchr_iter(b'\n', text).count() + usize::from(!text.is_empty() && !text.ends_with(b"\n"))
}

fn lines(sign: u8, text: &[u8], out: &mut Vec<u8>) {
    for line in text.split_inclusive(|&b| b == b'\n') {
        out.push(sign);
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.extend_from_slice(b"\n\\ No newline at end of file\n");
        }
    }
}

/// Relative names get git's `a/` and `b/`, so `git apply` and `patch -p1` work.
/// Names with special characters are quoted the way git quotes them.
fn file_name(side: &[u8], name: &[u8], out: &mut Vec<u8>) {
    let mut full = Vec::new();
    if !name.starts_with(b"/") {
        full.extend_from_slice(side);
    }
    full.extend_from_slice(name.strip_prefix(b"./").unwrap_or(name));
    if full.iter().any(|&b| b < b' ' || b == b'"' || b == b'\\') {
        out.push(b'"');
        for &b in &full {
            match b {
                b'"' | b'\\' => out.extend_from_slice(&[b'\\', b]),
                0..=31 => out.extend_from_slice(format!("\\{b:03o}").as_bytes()),
                _ => out.push(b),
            }
        }
        out.push(b'"');
    } else {
        out.extend_from_slice(&full);
        if full.contains(&b' ') {
            out.push(b'\t'); // tells patch where the name ends
        }
    }
    out.push(b'\n');
}
