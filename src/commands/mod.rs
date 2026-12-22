use crate::core::{
    ByteView, Command, ExecutionContext, Output, Pipeline, Progress, Shape, Views, push_decimal,
};
use crate::engine::{AtEnd, FuzzyMatcher, SemanticMatcher, StructuralRegex, simd};
use std::cell::RefCell;
use std::rc::Rc;

mod replacement;
pub use replacement::ReplacementTemplate;

mod substitute;
pub use substitute::SubstituteCommand;

mod tree;
pub use tree::{BracketIndex, CollapseCommand, ExpandCommand};

/// `x/re/`: replace each view with its matches.
pub struct ExtractCommand {
    pub re: StructuralRegex,
}

impl Command for ExtractCommand {
    fn apply<'a>(&'a self, views: Views<'a>, _ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        if let Some(require_newline) = self.re.line_split() {
            return Box::new(views.flat_map(move |v| Lines::new(v, require_newline)));
        }
        Box::new(views.flat_map(move |view| {
            self.re
                .matches(view.slice, AtEnd::Drop)
                .map(move |(start, end)| view.part(start..end))
        }))
    }

    fn shape(&self) -> Shape<'_> {
        match self.re.line_split() {
            Some(require_newline) => Shape::Lines { require_newline },
            None => Shape::Other,
        }
    }
}

/// The lines of a buffer, each including its newline.
struct Lines<'a> {
    rest: ByteView<'a>,
    require_newline: bool,
}

impl<'a> Lines<'a> {
    fn new(text: ByteView<'a>, require_newline: bool) -> Self {
        Self {
            rest: text,
            require_newline,
        }
    }
}

impl<'a> Iterator for Lines<'a> {
    type Item = ByteView<'a>;

    #[inline]
    fn next(&mut self) -> Option<ByteView<'a>> {
        let text = self.rest.slice;
        if text.is_empty() {
            return None;
        }
        let end = match simd::memchr(b'\n', text) {
            Some(newline) => newline + 1,
            None if self.require_newline => return None,
            None => text.len(),
        };
        let line = self.rest.part(0..end);
        self.rest = self.rest.part(end..text.len());
        Some(line)
    }
}

/// `y/re/` and `z/re/`: replace each view with the gaps between matches.
pub struct YankCommand {
    pub re: StructuralRegex,
}

impl Command for YankCommand {
    fn apply<'a>(&'a self, views: Views<'a>, _ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.flat_map(move |view| {
            let text = view.slice;
            let mut matches = self.re.matches(text, AtEnd::Drop);
            let mut gap_start = 0;
            let mut done = false;
            std::iter::from_fn(move || {
                while !done {
                    let (gap_end, next_start) = matches.next().unwrap_or_else(|| {
                        done = true;
                        (text.len(), text.len())
                    });
                    let gap = gap_start..gap_end;
                    gap_start = next_start;
                    if !gap.is_empty() {
                        return Some(view.part(gap));
                    }
                }
                None
            })
        }))
    }
}

/// `g/re/` keeps views containing a match; `v/re/` (`invert`) rejects them.
pub struct FilterCommand {
    pub re: StructuralRegex,
    pub invert: bool,
}

impl Command for FilterCommand {
    fn apply<'a>(&'a self, views: Views<'a>, _ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.filter(move |view| self.re.is_match(view.slice) != self.invert))
    }

    fn shape(&self) -> Shape<'_> {
        Shape::Filter {
            re: &self.re,
            invert: self.invert,
        }
    }
}

/// `~k/pattern/`: keep views containing a substring within edit distance `k`.
pub struct FuzzyCommand {
    pub matcher: FuzzyMatcher,
}

impl Command for FuzzyCommand {
    fn apply<'a>(&'a self, views: Views<'a>, _ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.filter(move |view| self.matcher.is_match(view.slice)))
    }
}

/// `:sem:/concept/`: keep views mentioning any term in the concept's lexicon row.
pub struct SemanticCommand {
    pub matcher: SemanticMatcher,
}

impl Command for SemanticCommand {
    fn apply<'a>(&'a self, views: Views<'a>, _ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.filter(move |view| self.matcher.is_match(view.slice)))
    }
}

/// `@{ awk program }`: run an awk program with each view as a record. Views
/// pass through unchanged.
pub struct AwkProgramCommand {
    pub program: Rc<crate::awk::Program>,
    pub state: RefCell<crate::awk::Interp>,
    /// Inside a block, `BEGIN` and `END` run once per block execution. At the
    /// top level they run once per invocation, however many files are read.
    pub nested: bool,
}

impl Command for AwkProgramCommand {
    fn apply<'a>(&'a self, mut views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        let mut began = !self.nested;
        let mut ended = !self.nested;
        Box::new(std::iter::from_fn(move || {
            if !began {
                began = true;
                if let Err(error) = self.state.borrow_mut().run_begin(ctx.out) {
                    ctx.fail(error);
                }
            }
            if ctx.stopped() {
                return None;
            }
            // Pull before borrowing: an upstream stage may be another awk action.
            if let Some(view) = views.next() {
                if ctx.stopped() {
                    return None;
                }
                let mut state = self.state.borrow_mut();
                state.enter_file(ctx.file_index, ctx.file_name);
                if let Err(error) = state.run_record(view.slice, ctx.out) {
                    ctx.fail(error);
                    return None;
                }
                if state.exiting() {
                    ctx.request_stop();
                    if self.nested {
                        ended = true;
                        if let Err(error) = state.run_end(ctx.out) {
                            ctx.fail(error);
                        }
                    }
                    return None;
                }
                return Some(view);
            }
            if !ended {
                ended = true;
                if let Err(error) = self.state.borrow_mut().run_end(ctx.out) {
                    ctx.fail(error);
                }
            }
            None
        }))
    }

    fn begin(&self, out: &Output) -> anyhow::Result<Progress> {
        if self.nested {
            return Ok(Progress::Continue);
        }
        let mut state = self.state.borrow_mut();
        state.run_begin(out)?;
        Ok(if state.exiting() {
            Progress::SkipInput
        } else {
            Progress::Continue
        })
    }

    fn end(&self, out: &Output) -> anyhow::Result<()> {
        if self.nested {
            return Ok(());
        }
        self.state.borrow_mut().run_end(out)
    }

    fn exit_status(&self) -> Option<i32> {
        self.state.borrow().exit_status()
    }

    fn is_stateful(&self) -> bool {
        true
    }

    fn reads_input(&self) -> bool {
        self.nested || !self.program.is_begin_only()
    }
}

/// `{ ... }`: run a sub-pipeline on each view and splice in its output views.
pub struct GroupCommand {
    pub pipeline: Pipeline,
}

impl Command for GroupCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.flat_map(move |view| self.pipeline.execute(view, ctx)))
    }

    fn block(&self) -> Option<&Pipeline> {
        Some(&self.pipeline)
    }

    fn shape(&self) -> Shape<'_> {
        match self.pipeline.commands.as_slice() {
            [only] => match only.shape() {
                Shape::Substitute(s) => Shape::SubstituteBlock(s),
                _ => Shape::Other,
            },
            _ => Shape::Other,
        }
    }
}

/// `c/text/`: replace each view with `text`.
pub struct ChangeCommand {
    pub replacement: Rc<[u8]>,
}

impl Command for ChangeCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.map_while(move |view| {
            let range = ctx.require_source(view, "c")?;
            ctx.change(range, Rc::clone(&self.replacement));
            Some(ByteView::generated(&self.replacement))
        }))
    }

    fn rewrites(&self) -> bool {
        true
    }
}

/// `p`: print each view, adding a newline only when it lacks one.
pub struct PrintCommand;

impl Command for PrintCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.inspect(move |view| {
            ctx.print_location(*view);
            let terminated = view.slice.last() == Some(&b'\n');
            ctx.out
                .record(view.slice, if terminated { b"" } else { b"\n" });
        }))
    }

    fn shape(&self) -> Shape<'_> {
        Shape::Print
    }
}

/// `/re/ { ... }`: run the block on each view that matches; every view passes
/// through to the next command.
pub struct WhenCommand {
    pub re: StructuralRegex,
    pub pipeline: Pipeline,
}

impl Command for WhenCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.inspect(move |view| {
            if self.re.is_match(view.slice) {
                self.pipeline.drain(*view, ctx);
            }
        }))
    }

    fn block(&self) -> Option<&Pipeline> {
        Some(&self.pipeline)
    }

    fn shape(&self) -> Shape<'_> {
        match self.pipeline.commands.as_slice() {
            [only] if matches!(only.shape(), Shape::Print) => Shape::PrintMatching(&self.re),
            _ => Shape::Other,
        }
    }
}

/// `=`: print each view's source range as `start,end,length`.
pub struct OffsetsCommand;

impl Command for OffsetsCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        let mut line = Vec::with_capacity(64);
        Box::new(views.map_while(move |view| {
            let (start, end) = ctx.require_source(view, "=")?;
            line.clear();
            ctx.print_location(view);
            for (n, separator) in [(start, b','), (end, b','), (end - start, b'\n')] {
                push_decimal(n as u64, &mut line);
                line.push(separator);
            }
            ctx.out.bytes(&line);
            Some(view)
        }))
    }
}

/// `t { ... }`: run the block if a substitution was made since the last test.
pub struct TestCommand {
    pub pipeline: Pipeline,
}

impl Command for TestCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.flat_map(move |view| -> Views<'a> {
            if ctx.substitution_made.replace(false) {
                self.pipeline.execute(view, ctx)
            } else {
                Box::new(std::iter::once(view))
            }
        }))
    }

    fn block(&self) -> Option<&Pipeline> {
        Some(&self.pipeline)
    }
}

/// `N`: merge each adjacent pair of views into the source range spanning both.
pub struct NextCommand;

impl Command for NextCommand {
    fn apply<'a>(&'a self, mut views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(std::iter::from_fn(move || {
            let first = views.next()?;
            let Some(second) = views.next() else {
                return Some(first);
            };
            let (s1, e1) = ctx.require_source(first, "N")?;
            let (s2, e2) = ctx.require_source(second, "N")?;
            Some(ByteView::new(&ctx.source[s1.min(s2)..e1.max(e2)]))
        }))
    }
}

/// `m/re/ { ... }`: run the block on each match, in order.
pub struct MapCommand {
    pub re: StructuralRegex,
    pub pipeline: Pipeline,
}

impl Command for MapCommand {
    fn apply<'a>(&'a self, views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        Box::new(views.flat_map(move |view| {
            self.re
                .matches(view.slice, AtEnd::Drop)
                .flat_map(move |(start, end)| self.pipeline.execute(view.part(start..end), ctx))
        }))
    }

    fn block(&self) -> Option<&Pipeline> {
        Some(&self.pipeline)
    }
}

/// `r/sep/`: join all current views into one generated view.
pub struct ReduceCommand {
    pub separator: Vec<u8>,
}

impl Command for ReduceCommand {
    fn apply<'a>(&'a self, mut views: Views<'a>, ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        let mut done = false;
        Box::new(std::iter::from_fn(move || {
            if done {
                return None;
            }
            done = true;
            let mut joined = views.next()?.slice.to_vec();
            for view in views.by_ref() {
                joined.extend_from_slice(&self.separator);
                joined.extend_from_slice(view.slice);
            }
            Some(ByteView::generated(ctx.keep(joined)))
        }))
    }
}

/// Fused `x/.*\n/ g/re/` or `x/.*\n/ v/re/`.
///
/// Works the way grep does: search the whole buffer, then extend each hit to
/// its line. Line bookkeeping is paid per selected line, not per input line.
/// `parser::optimize` only builds this for patterns where
/// [`StructuralRegex::is_line_bound`] holds, which makes it equivalent to the
/// two commands it replaces.
pub struct LineFilterCommand {
    pub re: StructuralRegex,
    pub invert: bool,
    pub require_newline: bool,
}

impl LineFilterCommand {
    /// Next line at or after `from` (a line start) containing a match.
    #[inline]
    fn next_match(&self, text: &[u8], from: usize) -> Option<(usize, usize)> {
        if from >= text.len() {
            return None;
        }
        let (hit, _) = self.re.find_at(text, from)?;
        if hit == text.len() && text.last() == Some(&b'\n') {
            return None; // the phantom empty line after the final newline
        }
        let start = simd::memrchr(b'\n', &text[from..hit]).map_or(from, |n| from + n + 1);
        match simd::memchr(b'\n', &text[hit..]) {
            Some(newline) => Some((start, hit + newline + 1)),
            None if self.require_newline => None,
            None => Some((start, text.len())),
        }
    }
}

impl Command for LineFilterCommand {
    fn apply<'a>(&'a self, views: Views<'a>, _ctx: &'a ExecutionContext<'a>) -> Views<'a> {
        if self.invert {
            return Box::new(views.flat_map(move |view| {
                let text = view.slice;
                // Lines before `hit` are known not to match.
                let mut hit = self.next_match(text, 0);
                let mut at = 0;
                std::iter::from_fn(move || {
                    while let Some((start, end)) = hit {
                        if at < start {
                            break;
                        }
                        at = end;
                        hit = self.next_match(text, at);
                    }
                    let line =
                        Lines::new(view.part(at..text.len()), self.require_newline).next()?;
                    at += line.slice.len();
                    Some(line)
                })
            }));
        }
        Box::new(views.flat_map(move |view| {
            let mut at = 0;
            std::iter::from_fn(move || {
                let (start, end) = self.next_match(view.slice, at)?;
                at = end;
                Some(view.part(start..end))
            })
        }))
    }
}
