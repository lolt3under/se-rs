use crate::commands::*;
use crate::core::{Command, Pipeline, Shape};
use crate::engine::{Flags, StructuralRegex};
use anyhow::{Result, anyhow, bail};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Deepest `{ ... }` nesting accepted. Execution recurses once per level.
const MAX_DEPTH: usize = 200;

/// Settings that come from the command line rather than the program text.
#[derive(Clone, Debug, Default)]
pub struct Options {
    /// awk variables assigned before `BEGIN` (`-v name=value`).
    pub variables: Vec<(String, String)>,
    /// Abort an awk action after this much work: one unit per statement and
    /// per 64 bytes of text built. For fuzzing.
    pub step_limit: Option<u64>,
    /// Abort awk actions soon after this becomes true.
    pub interrupt: Option<Arc<AtomicBool>>,
    /// Leave awk's `ENVIRON` empty, for programs that should not see secrets.
    pub hide_environment: bool,
    /// Prefix printed views with `FILE:LINE:`.
    pub locations: bool,
}

struct Parser<'a> {
    input: &'a str,
    pos: usize,
    depth: usize,
    options: &'a Options,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<char> {
        self.input[self.pos..].chars().next()
    }

    fn advance_while<F>(&mut self, condition: F)
    where
        F: Fn(char) -> bool,
    {
        while let Some(c) = self.peek() {
            if condition(c) {
                self.pos += c.len_utf8();
            } else {
                break;
            }
        }
    }

    fn skip_whitespace(&mut self) {
        self.advance_while(|c| c.is_whitespace());
    }

    /// Skips whitespace, `;`, and `#` comments between commands.
    fn skip_separators(&mut self) {
        loop {
            self.advance_while(|c| c.is_whitespace() || c == ';');
            if self.peek() != Some('#') {
                return;
            }
            self.advance_while(|c| c != '\n');
        }
    }

    /// Reads a `/regex/`-style delimited segment. The first character is taken
    /// as the delimiter, and everything up to the next unescaped delimiter is
    /// returned (without the delimiters). `\` escapes the following character.
    fn parse_pattern(&mut self) -> Result<&'a str> {
        let delimiter = self
            .peek()
            .ok_or_else(|| anyhow!("Expected delimiter, got EOF"))?;
        self.pos += delimiter.len_utf8();
        self.read_until(delimiter)
    }

    /// Reads bytes up to (and consuming) the next unescaped `delimiter`.
    fn read_until(&mut self, delimiter: char) -> Result<&'a str> {
        let start = self.pos;
        let mut escaped = false;
        while let Some(c) = self.peek() {
            self.pos += c.len_utf8();
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == delimiter {
                return Ok(&self.input[start..self.pos - delimiter.len_utf8()]);
            }
        }
        Err(anyhow!(
            "Unterminated pattern, expected delimiter '{}'",
            delimiter
        ))
    }

    /// Consumes a run of trailing flag letters glued to a closing delimiter.
    /// Only the known flags (`i`/`I`, `m`/`M`, `s`, `g`, and a `s///N` numeric
    /// occurrence selector) are consumed, so a following command (`p`, `=`, `x`,
    /// …) is left intact even with no space. `I`/`M` are GNU sed's uppercase
    /// aliases for case-insensitive / multi-line.
    fn parse_flags(&mut self) -> Flags {
        let mut f = Flags::default();
        while let Some(c) = self.peek() {
            match c {
                'i' | 'I' => f.case_insensitive = true,
                's' => f.dot_all = true,
                'g' => f.global = true,
                'm' | 'M' => {} // multi-line is the default in se
                '0'..='9' => {
                    let d = c as usize - '0' as usize;
                    f.occurrence = Some(
                        f.occurrence
                            .unwrap_or(0)
                            .saturating_mul(10)
                            .saturating_add(d),
                    );
                }
                _ => break,
            }
            self.pos += c.len_utf8();
        }
        f
    }

    /// Parses a `{ ... }` block, assuming the opening `{` has NOT yet been
    /// consumed. Returns the inner pipeline.
    fn parse_block(&mut self) -> Result<Pipeline> {
        let open = self.peek();
        if open != Some('{') {
            return Err(anyhow!("Expected '{{' to open a block"));
        }
        if self.depth == MAX_DEPTH {
            bail!("blocks are nested more than {MAX_DEPTH} levels deep");
        }
        self.pos += 1;
        self.depth += 1;
        let inner = self.parse_pipeline()?;
        self.depth -= 1;
        self.skip_whitespace();
        match self.peek() {
            Some('}') => {
                self.pos += 1;
                Ok(inner)
            }
            Some(other) => Err(anyhow!("Expected '}}', found '{}'", other)),
            None => Err(anyhow!("Unterminated block: expected closing '}}'")),
        }
    }

    fn parse_pattern_with_flags(&mut self) -> Result<StructuralRegex> {
        let pattern = self.parse_pattern()?;
        let flags = self.parse_flags();
        StructuralRegex::compile_with(pattern, flags)
    }

    fn parse_pipeline(&mut self) -> Result<Pipeline> {
        let mut pipeline = Pipeline::new();

        loop {
            self.skip_separators();

            if self.pos >= self.input.len() {
                break;
            }

            let c = self.peek().unwrap();

            // A closing brace ends a sub-pipeline; let the caller consume it.
            if c == '}' {
                break;
            }

            self.pos += c.len_utf8();

            match c {
                'x' | 'y' | 'z' | 'g' | 'v' => {
                    let re = self.parse_pattern_with_flags()?;
                    pipeline.push(match c {
                        'x' => Box::new(ExtractCommand { re }),
                        'y' | 'z' => Box::new(YankCommand { re }),
                        _ => Box::new(FilterCommand {
                            re,
                            invert: c == 'v',
                        }),
                    });
                }
                'c' => {
                    let text = self.parse_pattern()?;
                    pipeline.push(Box::new(ChangeCommand {
                        replacement: Rc::from(unescape(text)),
                    }));
                }
                'p' => pipeline.push(Box::new(PrintCommand)),
                '=' => pipeline.push(Box::new(OffsetsCommand)),
                'N' => pipeline.push(Box::new(NextCommand)),
                // Structural tree navigation: `+` widens to the enclosing
                // bracketed block, `-` descends into the first bracket pair.
                '+' => pipeline.push(Box::new(ExpandCommand)),
                '-' => pipeline.push(Box::new(CollapseCommand)),
                '~' => {
                    // Fuzzy selector `~k/pattern/`: keep views within edit
                    // distance k of the literal pattern.
                    let mut k = 0usize;
                    let mut saw_digit = false;
                    while let Some(d) = self.peek() {
                        if let Some(v) = d.to_digit(10) {
                            k = k.saturating_mul(10).saturating_add(v as usize);
                            saw_digit = true;
                            self.pos += d.len_utf8();
                        } else {
                            break;
                        }
                    }
                    if !saw_digit {
                        return Err(anyhow!("~ fuzzy match needs a distance, e.g. ~2/pattern/"));
                    }
                    let pattern = self.parse_pattern()?;
                    let matcher = crate::engine::FuzzyMatcher::new(&unescape(pattern), k);
                    pipeline.push(Box::new(FuzzyCommand { matcher }));
                }
                ':' => {
                    // Named modifier `:name:/arg/`. Currently only `:sem:` —
                    // concept-based matching against the built-in lexicon.
                    let modifier = self.read_until(':')?;
                    match modifier {
                        "sem" => {
                            self.skip_whitespace();
                            let concept = self.parse_pattern()?;
                            let matcher = crate::engine::SemanticMatcher::new(concept)?;
                            pipeline.push(Box::new(SemanticCommand { matcher }));
                        }
                        other => {
                            return Err(anyhow!(
                                "unknown modifier ':{}:' (only ':sem:' is supported)",
                                other
                            ));
                        }
                    }
                }
                '@' => {
                    // Awk action `@{ program }`: each incoming view is a record.
                    self.skip_whitespace();
                    if self.peek() != Some('{') {
                        bail!("@ awk action requires a '{{ ... }}' block");
                    }
                    self.pos += 1;
                    // The awk lexer finds the closing brace, so braces inside
                    // its strings, comments, and regexes need no special case.
                    let (program, consumed) =
                        crate::awk::Program::parse_block(&self.input[self.pos..])?;
                    self.pos += consumed;
                    let program = Rc::new(program);
                    let mut state = crate::awk::Interp::new(
                        Rc::clone(&program),
                        !self.options.hide_environment,
                    );
                    state.set_limits(self.options.step_limit, self.options.interrupt.clone());
                    for (name, value) in &self.options.variables {
                        state.assign(name, value)?;
                    }
                    pipeline.push(Box::new(AwkProgramCommand {
                        program,
                        state: RefCell::new(state),
                        nested: self.depth > 0,
                    }));
                }
                '{' => {
                    self.pos -= 1; // hand the '{' to parse_block
                    let sub = self.parse_block()?;
                    pipeline.push(Box::new(GroupCommand { pipeline: sub }));
                }
                '/' => {
                    // Awk-style `/pattern/[flags] { ... }` (or bare `/pattern/` => print).
                    self.pos -= c.len_utf8(); // step back so parse_pattern sees the delimiter
                    let re = self.parse_pattern_with_flags()?;

                    self.skip_whitespace();
                    let action = if self.peek() == Some('{') {
                        self.parse_block()?
                    } else {
                        let mut p = Pipeline::new();
                        p.push(Box::new(PrintCommand));
                        p
                    };
                    pipeline.push(Box::new(WhenCommand {
                        re,
                        pipeline: action,
                    }));
                }
                'm' => {
                    let re = self.parse_pattern_with_flags()?;
                    self.skip_whitespace();
                    let sub = self.parse_block()?;
                    pipeline.push(Box::new(MapCommand { re, pipeline: sub }));
                }
                't' => {
                    self.skip_whitespace();
                    let sub = self.parse_block()?;
                    pipeline.push(Box::new(TestCommand { pipeline: sub }));
                }
                's' => {
                    let delimiter = self
                        .peek()
                        .ok_or_else(|| anyhow!("s/// requires a delimiter"))?;
                    self.pos += delimiter.len_utf8();
                    let pattern = self.read_until(delimiter)?;
                    let replacement = self.read_until(delimiter)?;
                    let flags = self.parse_flags();
                    if flags.occurrence == Some(0) {
                        return Err(anyhow!("s/// occurrence selector may not be zero"));
                    }
                    let re = StructuralRegex::compile_with(pattern, flags)?;
                    let template = ReplacementTemplate::compile(replacement, &re);
                    pipeline.push(Box::new(SubstituteCommand {
                        re,
                        template: Rc::new(template),
                        global: flags.global,
                        occurrence: flags.occurrence.unwrap_or(1),
                        per_line: false,
                    }));
                }
                'r' => {
                    let separator = self.parse_pattern()?;
                    pipeline.push(Box::new(ReduceCommand {
                        separator: unescape(separator),
                    }));
                }
                _ => return Err(anyhow!("Unexpected command character: '{}'", c)),
            }
        }

        Ok(pipeline)
    }
}

/// Expands the small set of C-style escapes that are useful in replacement
/// and separator text (`\n`, `\t`, `\r`, `\0`, `\xNN`, `\\`, and `\<delim>`). Unknown
/// escapes keep the following character verbatim.
fn unescape(s: &str) -> Vec<u8> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' && i + 1 < bytes.len() {
            let next = bytes[i + 1];
            match next {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'0' => out.push(0),
                b'x' if hex(bytes.get(i + 2)).zip(hex(bytes.get(i + 3))).is_some() => {
                    let digits = hex(bytes.get(i + 2)).zip(hex(bytes.get(i + 3)));
                    out.extend(digits.map(|(high, low)| high << 4 | low));
                    i += 2;
                }
                other => out.push(other),
            }
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn hex(digit: Option<&u8>) -> Option<u8> {
    (*digit? as char).to_digit(16).map(|d| d as u8)
}

/// Parse `program` into an optimized pipeline.
pub fn parse(program: &str, options: &Options) -> Result<Pipeline> {
    parse_unoptimized(program, options).map(optimize)
}

/// Parse without fusing commands. The optimizer must never change output, and
/// the test suites compare against this to prove it.
pub fn parse_unoptimized(program: &str, options: &Options) -> Result<Pipeline> {
    let mut parser = Parser {
        input: program,
        pos: 0,
        depth: 0,
        options,
    };
    // A program that begins with `/` is a line predicate.
    parser.skip_separators();
    let line_predicate = parser.peek() == Some('/');

    let mut pipeline = parser.parse_pipeline()?;
    if parser.pos < program.len() {
        bail!("Unexpected '{}' at end of program", &program[parser.pos..]);
    }
    if line_predicate {
        let re = StructuralRegex::compile_with(r".*\n?", Flags::default())?;
        pipeline.commands.insert(0, Box::new(ExtractCommand { re }));
    }
    Ok(pipeline)
}

/// Fuse adjacent commands into whole-buffer searches.
///
/// A line splitter followed by something that looks at one line at a time does
/// per-line work even when almost no line matters. When the pattern cannot
/// match across, or tell apart, a line boundary
/// ([`StructuralRegex::is_line_bound`]) searching the whole buffer gives the
/// same answer:
///
/// - `x/.*\n/ g/re/` and `v/re/` become one [`LineFilterCommand`];
/// - a final `/re/` becomes the same filter followed by `p`;
/// - a final `x/.*\n?/ { s/re/.../ }` becomes one line-aware `s`.
///
/// Only the top level is rewritten; blocks run as written.
fn optimize(pipeline: Pipeline) -> Pipeline {
    let mut out: Vec<Box<dyn Command>> = Vec::with_capacity(pipeline.commands.len());
    let mut rest = pipeline.commands.into_iter().peekable();

    while let Some(command) = rest.next() {
        let Shape::Lines { require_newline } = command.shape() else {
            out.push(command);
            continue;
        };
        let fused: Option<Vec<Box<dyn Command>>> = match rest.peek().map(|next| next.shape()) {
            Some(Shape::Filter { re, invert }) if re.is_line_bound() => {
                Some(vec![Box::new(LineFilterCommand {
                    re: re.clone(),
                    invert,
                    require_newline,
                })])
            }
            // The next two pass every line through, or none of them usefully,
            // so they are equivalent only when nothing consumes their output.
            Some(Shape::PrintMatching(re)) if re.is_line_bound() => Some(vec![
                Box::new(LineFilterCommand {
                    re: re.clone(),
                    invert: false,
                    require_newline,
                }),
                Box::new(PrintCommand),
            ]),
            Some(Shape::SubstituteBlock(s)) if s.re.is_line_bound() && !require_newline => {
                Some(vec![Box::new(SubstituteCommand {
                    per_line: true,
                    ..s.clone()
                })])
            }
            _ => None,
        };
        let needs_last = matches!(
            rest.peek().map(|next| next.shape()),
            Some(Shape::PrintMatching(_) | Shape::SubstituteBlock(_))
        );
        match fused {
            Some(fused) if !needs_last || rest.len() == 1 => {
                rest.next();
                out.extend(fused);
            }
            _ => out.push(command),
        }
    }
    Pipeline { commands: out }
}
