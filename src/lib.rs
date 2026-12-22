//! Engine behind the `se` command.
//!
//! This crate is published for its binary. The library exists so the binary,
//! the tests, and the fuzz targets run the same code; **its API may change in
//! any release**.
//!
//! ```
//! let out = se_rs::run("s/old/new/g", b"old hat").unwrap();
//! assert_eq!(out, b"new hat");
//! ```

mod awk;
mod commands;
mod core;
mod diff;
mod engine;
pub mod files;
pub mod mcp;
mod parser;
mod platform;
#[doc(hidden)]
pub mod testing;

pub use crate::core::MmapSource;
pub use parser::Options;
pub use platform::{WatchEvent, run_watch_loop};

use crate::core::{ByteView, ExecutionContext, Output, Pipeline, Progress, Shape};
use anyhow::{Context, Result};
use std::io::Write;

/// Stack for parsing and running. Both recurse with program nesting, and awk
/// functions recurse with the data; the limits that turn runaway recursion into
/// an error are sized for this. The pages are only committed if touched.
const STACK: usize = 256 * 1024 * 1024;

/// Run `f` on a thread with enough stack for any accepted program.
pub fn with_stack<T: Send>(f: impl FnOnce() -> T + Send) -> T {
    std::thread::scope(|scope| {
        let worker = std::thread::Builder::new()
            .stack_size(STACK)
            .spawn_scoped(scope, f)
            .expect("cannot start the worker thread");
        match worker.join() {
            Ok(value) => value,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// A parsed program plus the state it carries from one input to the next.
///
/// Call [`begin`](Self::begin), then [`transform`](Self::transform) or
/// [`edit`](Self::edit) for each input, then [`finish`](Self::finish).
pub struct Session {
    pipeline: Pipeline,
    out: Output,
    inputs: usize,
    edited: bool,
    stopped: bool,
    locations: bool,
}

/// How a completed run went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Status from awk `exit`, if any.
    pub exit_status: Option<i32>,
    /// Whether anything was printed by a command, or edited.
    pub selected: bool,
}

/// The effect of a program's edits on one input.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub edited: Vec<u8>,
    /// Unified diff; empty if the edits change nothing.
    pub diff: Vec<u8>,
    pub edits: usize,
}

impl Session {
    pub fn new(program: &str, options: &Options, sink: Box<dyn Write>) -> Result<Self> {
        let mut session = Self::with_pipeline(parser::parse(program, options)?, sink);
        session.locations = options.locations;
        Ok(session)
    }

    fn with_pipeline(pipeline: Pipeline, sink: Box<dyn Write>) -> Self {
        Self {
            pipeline,
            out: Output::new(sink),
            inputs: 0,
            edited: false,
            stopped: false,
            locations: false,
        }
    }

    /// Run start-of-run actions.
    pub fn begin(&mut self) -> Result<()> {
        for command in &self.pipeline.commands {
            if command.begin(&self.out)? == Progress::SkipInput {
                self.stopped = true;
                break;
            }
        }
        Ok(())
    }

    /// False once the program wants no more input (awk `exit`), or if it never
    /// did (an awk action with only `BEGIN`).
    pub fn wants_input(&self) -> bool {
        !self.stopped
            && match self.pipeline.commands.as_slice() {
                [only] => only.reads_input(),
                _ => true,
            }
    }

    /// True if the result for one input can depend on earlier ones.
    pub fn is_stateful(&self) -> bool {
        self.pipeline.is_stateful()
    }

    /// True if the program contains a command that edits.
    pub fn rewrites(&self) -> bool {
        self.pipeline.has_mutator()
    }

    /// Whether anything was printed or edited since the last call.
    pub fn take_selected(&mut self) -> bool {
        std::mem::take(&mut self.edited) | self.out.take_wrote()
    }

    /// Run over one input, writing a unified diff of its edits to the sink.
    pub fn diff(&mut self, input: &[u8], name: &[u8]) -> Result<()> {
        if let Some(edits) = self.execute(input, name)? {
            let mut diff = Vec::new();
            diff::unified(name, input, &edits, &mut diff);
            self.out.document(&diff);
        }
        Ok(())
    }

    /// Run over one input, writing results to the sink. `name` is what awk sees
    /// as `FILENAME`.
    pub fn transform(&mut self, input: &[u8], name: &[u8]) -> Result<()> {
        // A lone substitution needs no edit list: write as it matches.
        if let [only] = self.pipeline.commands.as_slice() {
            if let Shape::Substitute(s) = only.shape() {
                self.inputs += 1;
                self.edited |= s.stream(input, &mut Document(&self.out))?;
                return Ok(());
            }
        }
        match self.execute(input, name)? {
            Some(edits) => edits.stitch(input, &mut Document(&self.out))?,
            None if self.pipeline.has_mutator() => self.out.document(input),
            None => {}
        }
        Ok(())
    }

    /// Run over one input, returning what its edits would do, or `None` if there
    /// are none.
    pub fn plan(&mut self, input: &[u8], name: &[u8]) -> Result<Option<Plan>> {
        let Some(edits) = self.execute(input, name)? else {
            return Ok(None);
        };
        let mut plan = Plan::default();
        diff::unified(name, input, &edits, &mut plan.diff);
        edits.stitch(input, &mut plan.edited)?;
        let Ok(()) = edits.for_each(|_| {
            plan.edits += 1;
            Ok::<_, std::convert::Infallible>(())
        });
        Ok(Some(plan))
    }

    /// Run over one input, returning its new contents, or `None` if the program
    /// made no edits. `p` and friends still write to the sink.
    pub fn edit(&mut self, input: &[u8], name: &[u8]) -> Result<Option<Vec<u8>>> {
        let Some(edits) = self.execute(input, name)? else {
            return Ok(None);
        };
        let mut edited = Vec::with_capacity(input.len());
        edits.stitch(input, &mut edited)?;
        Ok(Some(edited))
    }

    /// Run the pipeline and return the edits it recorded, if there are any.
    fn execute(&mut self, input: &[u8], name: &[u8]) -> Result<Option<crate::core::EditLog>> {
        self.inputs += 1;
        let mut ctx = ExecutionContext::new(input, &self.out, name, self.inputs);
        ctx.locations = self.locations;
        self.pipeline.drain(ByteView::new(input), &ctx);
        if let Some(error) = ctx.take_error() {
            return Err(error);
        }
        self.stopped |= ctx.stopped();
        let edits = ctx.edits.take();
        self.edited |= !edits.is_empty();
        Ok((!edits.is_empty()).then_some(edits))
    }

    /// Flush what has been printed so far.
    pub fn flush(&self) -> Result<()> {
        self.out.finish().context("cannot write output")
    }

    /// Run end-of-run actions and flush.
    pub fn finish(self) -> Result<Outcome> {
        let result = self
            .pipeline
            .commands
            .iter()
            .try_for_each(|command| command.end(&self.out));
        self.flush()?;
        result?;
        Ok(Outcome {
            exit_status: self.pipeline.commands.iter().find_map(|c| c.exit_status()),
            selected: self.edited || self.out.wrote(),
        })
    }
}

/// The transformed document as a `Write`, routed through the shared output so
/// it stays ordered with what commands print.
struct Document<'o>(&'o Output);

impl Write for Document<'_> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.document(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Run `program` over `input` and return everything it writes.
pub fn run(program: &str, input: &[u8]) -> Result<Vec<u8>> {
    run_with(program, input, &Options::default(), true)
}

/// [`run`] with explicit options. `optimize: false` executes the pipeline
/// exactly as written, which is the reference the optimizer is tested against.
#[doc(hidden)]
pub fn run_with(program: &str, input: &[u8], options: &Options, optimize: bool) -> Result<Vec<u8>> {
    with_stack(|| {
        let captured = Captured::default();
        let sink = Box::new(captured.clone());
        let mut session = if optimize {
            Session::new(program, options, sink)?
        } else {
            Session::with_pipeline(parser::parse_unoptimized(program, options)?, sink)
        };
        session.begin()?;
        if session.wants_input() {
            session.transform(input, b"")?;
        }
        session.finish()?;
        Ok(captured.0.take())
    })
}

#[derive(Clone, Default)]
struct Captured(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
