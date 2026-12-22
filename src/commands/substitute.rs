//! `s/re/replacement/flags`.

use super::ReplacementTemplate;
use crate::core::{Command, Edit, ExecutionContext, Shape, Views};
use crate::engine::{AtEnd, StructuralRegex, simd};
use std::io::{self, Write};
use std::rc::Rc;

/// Substitute matches of `re`. With `global` every match from `occurrence`
/// onward is replaced, otherwise only that one.
#[derive(Clone)]
pub struct SubstituteCommand {
    pub re: StructuralRegex,
    pub template: Rc<ReplacementTemplate>,
    pub global: bool,
    /// 1-based index of the first match to replace.
    pub occurrence: usize,
    /// Treat each line of the view as its own text. Set only by the optimizer,
    /// for `x/.*\n?/ { s/.../.../ }`.
    pub per_line: bool,
}

impl SubstituteCommand {
    /// Call `emit(start, end, replacement)` for each match to replace.
    fn each_edit<E>(
        &self,
        text: &[u8],
        mut emit: impl FnMut(usize, usize, &[u8]) -> Result<(), E>,
    ) -> Result<(), E> {
        if self.per_line && text.is_empty() {
            return Ok(()); // no lines, so not even an empty match
        }
        // Lines matter only for counting matches.
        let per_line = self.per_line && !(self.global && self.occurrence == 1);
        let literal = self.template.as_literal();
        let mut matches = if literal.is_some() {
            self.re.matches(text, AtEnd::DropAfterNewline)
        } else {
            self.re.captures(text, AtEnd::DropAfterNewline)
        };
        let mut rendered = Vec::new();
        let mut nth = 0usize;
        // End of the line holding the latest match (`per_line` only).
        let mut line_end = 0;
        while let Some((start, end)) = matches.next() {
            if per_line && start >= line_end {
                nth = 0;
                line_end =
                    simd::memchr(b'\n', &text[start..]).map_or(usize::MAX, |n| start + n + 1);
            }
            nth += 1;
            if nth < self.occurrence {
                continue;
            }
            match literal {
                Some(bytes) => emit(start, end, bytes)?,
                None => {
                    rendered.clear();
                    self.template.render(
                        text,
                        |group| match group {
                            0 => Some((start, end)),
                            n => matches.group(n),
                        },
                        &mut rendered,
                    );
                    emit(start, end, &rendered)?;
                }
            }
            if !self.global {
                if !per_line || line_end >= text.len() {
                    break;
                }
                matches.seek(line_end);
            }
        }
        Ok(())
    }

    /// Write `text` with the substitution applied, without recording edits.
    /// Returns whether anything was replaced.
    pub fn stream<W: Write + ?Sized>(&self, text: &[u8], out: &mut W) -> io::Result<bool> {
        let mut cursor = 0;
        let mut any = false;
        self.each_edit(text, |start, end, replacement| {
            out.write_all(&text[cursor..start])?;
            out.write_all(replacement)?;
            cursor = end;
            any = true;
            Ok::<_, io::Error>(())
        })?;
        out.write_all(&text[cursor..])?;
        Ok(any)
    }

    fn edit_view(&self, view: &[u8], range: (usize, usize), ctx: &ExecutionContext<'_>) {
        let mut log = ctx.edits.borrow_mut();
        let earlier = log.within(range.0, range.1);
        if !earlier.is_empty() {
            // An earlier command already changed this view: substitute in the
            // text as it now stands, the way sed's pattern space works.
            if let Some(edits) = self.rebase(view, range, earlier) {
                log.replace_within(range.0, range.1, edits);
                ctx.substitution_made.set(true);
            }
            return;
        }
        let shared = self.template.as_literal().map(Rc::<[u8]>::from);
        let Ok(()) = self.each_edit(view, |start, end, replacement| {
            let replacement = shared.clone().unwrap_or_else(|| Rc::from(replacement));
            let (start, end) = (range.0 + start, range.0 + end);
            log.push(Edit::new(range, start, end, replacement));
            ctx.substitution_made.set(true);
            Ok::<_, std::convert::Infallible>(())
        });
    }

    /// Substitute in a view that already carries edits.
    ///
    /// Builds the edited text, matches against it, and expresses the result as
    /// source edits again. A match that touches an earlier edit absorbs it; an
    /// untouched edit stays separate, so later commands can still edit the
    /// source bytes in between. Returns `None` if nothing matched.
    fn rebase(&self, view: &[u8], range: (usize, usize), earlier: Vec<Edit>) -> Option<Vec<Edit>> {
        /// An earlier edit, with its span in the edited text.
        struct Placed {
            edit: Edit,
            text: (usize, usize),
        }

        let mut text = Vec::with_capacity(view.len());
        let mut placed: Vec<Placed> = Vec::with_capacity(earlier.len());
        let mut cursor = range.0;
        for edit in earlier {
            if edit.start < cursor {
                continue; // overlapped, so the stitcher would drop it
            }
            text.extend_from_slice(&view[cursor - range.0..edit.start - range.0]);
            let start = text.len();
            text.extend_from_slice(&edit.replacement);
            cursor = edit.end;
            placed.push(Placed {
                text: (start, text.len()),
                edit,
            });
        }
        text.extend_from_slice(&view[cursor - range.0..]);

        let mut found: Vec<(usize, usize, Vec<u8>)> = Vec::new();
        let Ok(()) = self.each_edit(&text, |start, end, replacement| {
            found.push((start, end, replacement.to_vec()));
            Ok::<_, std::convert::Infallible>(())
        });
        if found.is_empty() {
            return None;
        }

        let mut result = Vec::with_capacity(placed.len() + found.len());
        let mut placed = placed.into_iter().peekable();
        let mut found = found.into_iter().peekable();
        // Source and text offsets just past the latest earlier edit. Outside
        // edits the two advance together, which is how offsets are mapped back.
        let mut anchor = (range.0, 0);
        loop {
            let next_edit = placed.peek().map(|p| p.text);
            let next_match = found.peek().map(|m| (m.0, m.1));
            let (start, mut end) = match (next_edit, next_match) {
                (None, None) => break,
                // An earlier edit that no match touches is kept as it is.
                (Some(e), m) if m.is_none_or(|m| e.1 < m.0) => {
                    let kept = placed.next().expect("peeked");
                    anchor = (kept.edit.end, kept.text.1);
                    result.push(kept.edit);
                    continue;
                }
                (Some(e), Some(m)) if e.0 <= m.0 => e,
                (_, Some(m)) => m,
                (Some(_), None) => unreachable!("handled by the guard above"),
            };
            // Grow over everything touching the cluster, in text order.
            let source_start = anchor.0 + (start - anchor.1);
            let mut bytes = Vec::new();
            let mut copied = start;
            loop {
                if let Some(p) = placed.next_if(|p| p.text.0 <= end) {
                    end = end.max(p.text.1);
                    anchor = (p.edit.end, p.text.1);
                } else if let Some((from, to, replacement)) = found.next_if(|m| m.0 <= end) {
                    end = end.max(to);
                    bytes.extend_from_slice(&text[copied..from]);
                    bytes.extend_from_slice(&replacement);
                    copied = to;
                } else {
                    break;
                }
            }
            bytes.extend_from_slice(&text[copied..end]);
            let source_end = anchor.0 + (end - anchor.1);
            result.push(Edit::new(range, source_start, source_end, Rc::from(bytes)));
        }
        Some(result)
    }
}

impl Command for SubstituteCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.map_while(move |view| {
            let range = ctx.require_source(view, "s")?;
            self.edit_view(view.slice, range, ctx);
            Some(view)
        }))
    }

    fn rewrites(&self) -> bool {
        true
    }

    fn shape(&self) -> Shape<'_> {
        Shape::Substitute(self)
    }
}
