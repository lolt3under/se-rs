//! The tools offered to a model.
//!
//! Each takes a few obvious arguments, answers in compact text, and says what
//! to do differently when it fails. All of them are confined to the roots the
//! server was started with.

use crate::files::{self, Failure, Input, Report, Target, Walk};
use crate::{Options, Plan, Session};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Map, Value, json};
use std::fmt::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

const GUIDE: &str = include_str!("guide.md");
const LANGUAGE: &str = include_str!("../../docs/language.md");
const AWK: &str = include_str!("../../docs/awk.md");
const COOKBOOK: &str = include_str!("../../docs/cookbook.md");

/// Largest file a tool reads.
const MAX_FILE: u64 = 256 * 1024 * 1024;
/// Most text a tool returns, so one careless call cannot fill the context.
const MAX_OUTPUT: usize = 60_000;
/// Longest line shown whole; minified files have lines of megabytes.
const MAX_LINE: usize = 400;
const DEFAULT_RESULTS: usize = 100;
/// Bounds awk loops to a few seconds.
const STEP_LIMIT: u64 = 100_000_000;
/// Delimits generated programs. Not a character anyone searches for.
const DELIMITER: char = '\x01';

pub struct Tools {
    /// Canonical. Relative paths are taken from the first.
    roots: Vec<PathBuf>,
    read_only: bool,
    /// Held while files are changed, so that two edits never interleave.
    editing: Mutex<()>,
}

impl Tools {
    pub fn new(roots: &[PathBuf], read_only: bool) -> Result<Self> {
        let here = [PathBuf::from(".")];
        let roots = if roots.is_empty() { &here } else { roots };
        let roots = roots
            .iter()
            .map(|root| {
                let resolved = root
                    .canonicalize()
                    .with_context(|| format!("cannot use '{}'", root.display()))?;
                if !resolved.is_dir() {
                    bail!("'{}' is not a directory", root.display());
                }
                Ok(resolved)
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            roots,
            read_only,
            editing: Mutex::new(()),
        })
    }

    /// Tool definitions, always in the same order.
    pub fn list(&self) -> Vec<Value> {
        let paths = json!({
            "type": "array", "items": { "type": "string" },
            "description": "Files or directories, relative to the project root. Directories are searched recursively, honouring .gitignore and skipping hidden and binary files. Default: everything."
        });
        let glob = json!({
            "type": "array", "items": { "type": "string" },
            "description": "Limit directories to matching files, e.g. [\"*.rs\"] or [\"src/**\", \"!*.min.js\"]."
        });
        let literal = json!({
            "type": "boolean", "default": false,
            "description": "Take the pattern (and replacement) as plain text, not a regex."
        });
        let ignore_case = json!({ "type": "boolean", "default": false });
        let dry_run = json!({
            "type": "boolean", "default": false,
            "description": "Return the diff without changing any file."
        });
        let expected = json!({
            "type": "integer", "minimum": 0,
            "description": "Change nothing unless exactly this many edits would be made. Guards against a pattern that matches more than intended."
        });
        let program = json!({
            "type": "string",
            "description": "An se program. Call `help` first if you have not seen the language."
        });
        let reads = json!({ "readOnlyHint": true, "openWorldHint": false });
        let writes = json!({
            "readOnlyHint": false, "destructiveHint": true,
            "idempotentHint": false, "openWorldHint": false
        });

        let mut tools = vec![
            json!({
                "name": "search",
                "title": "Search files",
                "description": "Find lines matching a regex or plain text. Returns matching lines grouped by file as LINE:TEXT.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "Regular expression (Rust syntax), or plain text with literal: true. May contain \\n to match across lines." },
                        "paths": paths, "glob": glob, "literal": literal, "ignore_case": ignore_case,
                        "context": { "type": "integer", "minimum": 0, "default": 0, "description": "Lines to show around each match, as LINE-TEXT." },
                        "files_only": { "type": "boolean", "default": false, "description": "Return only file names and match counts." },
                        "max_results": { "type": "integer", "minimum": 1, "default": DEFAULT_RESULTS }
                    },
                    "required": ["pattern"], "additionalProperties": false
                },
                "annotations": reads
            }),
            json!({
                "name": "query",
                "title": "Run a read-only se program",
                "description": "Run an se program over files or over given text and return what it prints: structural selections, fuzzy matches, column sums, counts and reports. If the program edits, returns the diff (for files) or the edited text (for `text`) without changing anything.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "program": program, "paths": paths, "glob": glob,
                        "text": { "type": "string", "description": "Run over this text instead of files." }
                    },
                    "required": ["program"], "additionalProperties": false
                },
                "annotations": reads
            }),
            json!({
                "name": "help",
                "title": "se language help",
                "description": "Learn the se language. The default topic is a one-page guide with examples that is enough for most programs.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "topic": { "type": "string", "enum": ["guide", "language", "awk", "cookbook"], "default": "guide" }
                    },
                    "additionalProperties": false
                },
                "annotations": reads
            }),
        ];
        if !self.read_only {
            tools.push(json!({
                "name": "replace",
                "title": "Find and replace in files",
                "description": "Replace every match of a regex or plain text in files. Writes the files and returns a diff. If a file named in paths cannot be read, nothing is changed.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "pattern": { "type": "string", "description": "Regular expression, or plain text with literal: true. May span lines with \\n." },
                        "replacement": { "type": "string", "description": "New text. In regex mode $1 or ${name} is a group, $0 the match, $$ a dollar sign, and \\U \\L \\u \\l \\E change case. With literal: true, used exactly as given." },
                        "paths": paths, "glob": glob, "literal": literal, "ignore_case": ignore_case,
                        "expected": expected, "dry_run": dry_run
                    },
                    "required": ["pattern", "replacement"], "additionalProperties": false
                },
                "annotations": writes
            }));
            tools.push(json!({
                "name": "edit",
                "title": "Edit files with an se program",
                "description": "Run an se program over files, write the edits it makes, and return a diff. For edits that depend on structure, e.g. only inside a function, block, or lines matching a condition.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "program": program, "paths": paths, "glob": glob,
                        "expected": expected, "dry_run": dry_run
                    },
                    "required": ["program"], "additionalProperties": false
                },
                "annotations": writes
            }));
        }
        tools
    }

    /// Run a tool. `None` if there is no such tool.
    pub fn call(
        &self,
        name: &str,
        arguments: &Value,
        cancelled: &Arc<AtomicBool>,
    ) -> Option<Result<String>> {
        let run = || -> Result<Option<String>> {
            let schema = self.list().into_iter().find(|tool| tool["name"] == name);
            let Some(schema) = schema else {
                return Ok(None);
            };
            let arguments = Arguments::new(arguments, &schema["inputSchema"])?;
            match name {
                "search" => self.search(&arguments, cancelled),
                "query" => self.query(&arguments, cancelled),
                "help" => help(&arguments),
                "replace" => {
                    let program = replace_program(&arguments)?;
                    self.edit(&program, &arguments, cancelled)
                }
                _ => self.edit(arguments.required("program")?, &arguments, cancelled),
            }
            .map(Some)
        };
        run().transpose()
    }

    // -- tools ---------------------------------------------------------------

    fn search(&self, arguments: &Arguments, cancelled: &Arc<AtomicBool>) -> Result<String> {
        let pattern = arguments.required("pattern")?;
        let regex = pattern_source(pattern, arguments)?;
        let flags = if arguments.flag("ignore_case")? {
            "i"
        } else {
            ""
        };
        // `=` reports where the matches are; the lines are cut out here, where
        // context can be added. A pattern with a newline cannot match in a line.
        let spans_lines = pattern.contains('\n') || pattern.contains("\\n");
        let d = DELIMITER;
        let program = if spans_lines {
            format!("x{d}{regex}{d}{flags} =")
        } else {
            format!("x{d}.*\\n?{d} g{d}{regex}{d}{flags} =")
        };
        let limit = arguments
            .number("max_results")?
            .unwrap_or(DEFAULT_RESULTS)
            .max(1);
        let context = arguments.number("context")?.unwrap_or(0).min(100);
        let files_only = arguments.flag("files_only")?;

        let work = |session: &mut Session, target: &Target| {
            let Some(input) = self.load(target)? else {
                return Ok(None);
            };
            session.transform(input.as_slice(), b"")?;
            Ok(Some(input))
        };
        let mut found = String::new();
        let (mut shown, mut total, mut matched_files) = (0, 0, 0);
        let mut notes = Notes::default();
        let targets = self.targets(arguments, &mut notes)?;
        self.run(
            &program,
            &targets,
            work,
            cancelled,
            |target, report| {
                let Some(input) = report.result?.flatten() else {
                    return Ok(());
                };
                let matches = parse_offsets(&report.output);
                if matches.is_empty() {
                    return Ok(());
                }
                total += matches.len();
                matched_files += 1;
                if files_only {
                    if shown < limit {
                        shown += 1;
                        let _ =
                            writeln!(found, "{}: {}", self.display(&target.path), matches.len());
                    }
                } else if shown < limit && found.len() < MAX_OUTPUT {
                    let take = matches.len().min(limit - shown);
                    shown += take;
                    let _ = writeln!(found, "{}", self.display(&target.path));
                    show_matches(input.as_slice(), &matches[..take], context, &mut found);
                    found.push('\n');
                }
                Ok(())
            },
            &mut notes,
        )?;

        // Long lines or much context can fill the answer before the limit does.
        let full = found.len() >= MAX_OUTPUT;
        if total == 0 {
            found = format!("No matches in {} files.\n", targets.len());
        } else {
            let hidden = if files_only {
                matched_files > shown
            } else {
                total > shown
            };
            let _ = write!(found, "{total} matches in {matched_files} files");
            if hidden || full {
                let shown = if full { "some" } else { &shown.to_string() };
                let _ = write!(
                    found,
                    "; showing {shown}. Narrow the pattern, paths or glob, or raise max_results"
                );
            }
            found.push_str(".\n");
        }
        Ok(notes.append_to(found))
    }

    fn query(&self, arguments: &Arguments, cancelled: &Arc<AtomicBool>) -> Result<String> {
        let program = arguments.required("program")?;
        if let Some(text) = arguments.text("text")? {
            if arguments.has("paths") || arguments.has("glob") {
                bail!("give either `text` or `paths`, not both");
            }
            let output =
                crate::run_with(program, text.as_bytes(), &options(false, cancelled), true)?;
            return Ok(limit_text(&output));
        }
        let mut notes = Notes::default();
        let targets = self.targets(arguments, &mut notes)?;
        let many = targets.len() != 1;
        let work = |session: &mut Session, target: &Target| {
            let Some(input) = self.load(target)? else {
                return Ok(());
            };
            let name = self.display(&target.path);
            if session.rewrites() {
                session.diff(input.as_slice(), name.as_bytes())?;
            } else {
                session.transform(input.as_slice(), name.as_bytes())?;
            }
            Ok(())
        };
        let mut output = Vec::new();
        self.run_with(
            &options(many, cancelled),
            program,
            &targets,
            work,
            cancelled,
            |_, report| {
                // Keep a little more than is shown, to know that it was cut.
                let room = (2 * MAX_OUTPUT).saturating_sub(output.len());
                output.extend_from_slice(&report.output[..report.output.len().min(room)]);
                report.result.map(drop)
            },
            &mut notes,
        )?;
        let mut text = limit_text(&output);
        if text.is_empty() {
            text = format!(
                "The program printed nothing for {} files. Selectors are silent: end with `p` to print.\n",
                targets.len()
            );
        }
        Ok(notes.append_to(text))
    }

    fn edit(
        &self,
        program: &str,
        arguments: &Arguments,
        cancelled: &Arc<AtomicBool>,
    ) -> Result<String> {
        let dry_run = arguments.flag("dry_run")?;
        let expected = arguments.number("expected")?;
        // The lock guards files, not data, so a panic elsewhere spoils nothing.
        let _guard = self.editing.lock().unwrap_or_else(|e| e.into_inner());

        let mut notes = Notes::default();
        let targets = self.targets(arguments, &mut notes)?;
        let work = |session: &mut Session, target: &Target| {
            if !session.rewrites() {
                return Err(Failure::Program(anyhow!(
                    "this program makes no edits; use `s/old/new/g` or `c/text/`, or run it with `query`"
                )));
            }
            let Some(input) = self.load(target)? else {
                return Ok(None);
            };
            let name = self.display(&target.path);
            let plan = session.plan(input.as_slice(), name.as_bytes())?;
            Ok(plan
                .filter(|p| !p.diff.is_empty())
                .map(|plan| (input, plan)))
        };
        // Plan every file before touching any.
        let mut plans: Vec<(Target, Input, Plan)> = Vec::new();
        self.run(
            program,
            &targets,
            work,
            cancelled,
            |target, report| {
                if let Some((input, plan)) = report.result?.flatten() {
                    plans.push((target.clone(), input, plan));
                }
                Ok(())
            },
            &mut notes,
        )?;
        if notes.named_file_failed && !dry_run {
            bail!("nothing was changed: {}", notes.problems.join("; "));
        }

        let edits: usize = plans.iter().map(|(_, _, plan)| plan.edits).sum();
        if let Some(expected) = expected.filter(|&n| n != edits) {
            bail!(
                "nothing was changed: expected {expected} edits but the program makes {edits} in {} files",
                plans.len()
            );
        }
        if plans.is_empty() {
            return Ok(notes.append_to(format!(
                "No edits: nothing matched in {} files.\n",
                targets.len()
            )));
        }
        if !dry_run {
            for (target, _, _) in &plans {
                // Hooks and config under .git run commands.
                if target
                    .path
                    .components()
                    .any(|c| c.as_os_str().eq_ignore_ascii_case(".git"))
                {
                    bail!(
                        "nothing was changed: refusing to edit {} inside .git",
                        self.display(&target.path)
                    );
                }
            }
            if cancelled.load(Ordering::Relaxed) {
                bail!("cancelled");
            }
            for (done, (target, input, plan)) in plans.iter().enumerate() {
                files::replace(&target.path, input, "", &plan.edited).with_context(|| {
                    let written: Vec<_> = plans[..done]
                        .iter()
                        .map(|(t, _, _)| self.display(&t.path))
                        .collect();
                    match written.as_slice() {
                        [] => "nothing was changed".to_owned(),
                        _ => format!("stopped after changing {}", written.join(", ")),
                    }
                })?;
            }
        }
        let verb = if dry_run { "Would make" } else { "Made" };
        let mut diff = Vec::new();
        for (_, _, plan) in &plans {
            diff.extend_from_slice(&plan.diff);
        }
        let summary = format!("{verb} {edits} edits in {} files.\n", plans.len());
        Ok(notes.append_to(summary + &limit_text(&diff)))
    }

    // -- files ---------------------------------------------------------------

    /// Files named by `paths` and `glob`.
    fn targets(&self, arguments: &Arguments, notes: &mut Notes) -> Result<Vec<Target>> {
        let walk = Walk {
            globs: arguments.strings("glob")?,
            ..Walk::default()
        };
        let paths = arguments.strings("paths")?;
        let mut targets = Vec::new();
        if paths.is_empty() {
            for root in &self.roots {
                targets.extend(walk.files(root, |error| notes.add(&error))?);
            }
        }
        for path in &paths {
            targets.extend(walk.files(&self.resolve(path)?, |error| notes.add(&error))?);
        }
        targets.sort_unstable();
        targets.dedup_by(|a, b| a.path == b.path);
        Ok(targets)
    }

    /// Canonical form of a path given by the model, which must be in a root.
    fn resolve(&self, path: &str) -> Result<PathBuf> {
        let resolved = self.roots[0]
            .join(path)
            .canonicalize()
            .with_context(|| format!("cannot use '{path}'"))?;
        if !self.roots.iter().any(|root| resolved.starts_with(root)) {
            let roots: Vec<_> = self.roots.iter().map(|r| r.display().to_string()).collect();
            bail!(
                "'{path}' is outside the allowed directories: {}",
                roots.join(", ")
            );
        }
        Ok(resolved)
    }

    fn display(&self, path: &Path) -> String {
        let shown = path.strip_prefix(&self.roots[0]).unwrap_or(path);
        shown.to_string_lossy().into_owned()
    }

    /// Read a file, or `None` for a binary one found by a directory walk.
    fn load(&self, target: &Target) -> Result<Option<Input>, Failure> {
        let input = Input::load(&target.path, MAX_FILE).map_err(Failure::File)?;
        Ok((!target.discovered || !input.looks_binary()).then_some(input))
    }

    fn run<T: Send>(
        &self,
        program: &str,
        targets: &[Target],
        work: impl Fn(&mut Session, &Target) -> Result<T, Failure> + Sync,
        cancelled: &Arc<AtomicBool>,
        each: impl FnMut(&Target, Report<T>) -> Result<(), Failure>,
        notes: &mut Notes,
    ) -> Result<()> {
        self.run_with(
            &options(false, cancelled),
            program,
            targets,
            work,
            cancelled,
            each,
            notes,
        )
    }

    /// Run over all targets in order. A file that cannot be read becomes a
    /// note; a program error ends the run.
    #[allow(clippy::too_many_arguments)]
    fn run_with<T: Send>(
        &self,
        options: &Options,
        program: &str,
        targets: &[Target],
        work: impl Fn(&mut Session, &Target) -> Result<T, Failure> + Sync,
        cancelled: &Arc<AtomicBool>,
        mut each: impl FnMut(&Target, Report<T>) -> Result<(), Failure>,
        notes: &mut Notes,
    ) -> Result<()> {
        let nowhere = Target {
            path: PathBuf::new(),
            discovered: false,
        };
        let mut remaining = targets.iter();
        let mut failed = None;
        files::process_parallel(program, options, targets, work, |report| {
            if cancelled.load(Ordering::Relaxed) {
                failed = Some(anyhow!("cancelled"));
                return false;
            }
            // What `END` prints comes after the last file and belongs to none.
            let target = match report.result {
                Ok(None) => &nowhere,
                _ => remaining.next().unwrap_or(&nowhere),
            };
            match each(target, report) {
                Ok(()) => true,
                Err(Failure::File(error)) => {
                    notes.named_file_failed |= !target.discovered;
                    notes.add(&error);
                    true
                }
                Err(Failure::Program(error)) => {
                    failed = Some(error);
                    false
                }
            }
        })?;
        failed.map_or(Ok(()), Err)
    }
}

fn options(locations: bool, cancelled: &Arc<AtomicBool>) -> Options {
    Options {
        interrupt: Some(Arc::clone(cancelled)),
        step_limit: Some(STEP_LIMIT),
        // Environment variables hold credentials, and a model has no need of them.
        hide_environment: true,
        locations,
        ..Options::default()
    }
}

fn help(arguments: &Arguments) -> Result<String> {
    Ok(match arguments.text("topic")?.unwrap_or("guide") {
        "guide" => GUIDE,
        "language" => LANGUAGE,
        "awk" => AWK,
        "cookbook" => COOKBOOK,
        other => bail!("unknown topic '{other}'; choose guide, language, awk, or cookbook"),
    }
    .to_owned())
}

/// The pattern as regex source that can stand between delimiters.
fn pattern_source(pattern: &str, arguments: &Arguments) -> Result<String> {
    if pattern.is_empty() {
        bail!("`pattern` is empty");
    }
    if pattern.contains(DELIMITER) {
        bail!("`pattern` may not contain the control character U+0001");
    }
    Ok(if arguments.flag("literal")? {
        regex_syntax::escape(pattern)
    } else {
        pattern.to_owned()
    })
}

fn replace_program(arguments: &Arguments) -> Result<String> {
    let pattern = pattern_source(arguments.required("pattern")?, arguments)?;
    let replacement = arguments.required("replacement")?;
    if replacement.contains(DELIMITER) {
        bail!("`replacement` may not contain the control character U+0001");
    }
    let replacement = if arguments.flag("literal")? {
        replacement
            .replace('\\', "\\\\")
            .replace('$', "$$")
            .replace('&', "\\&")
    } else {
        replacement.to_owned()
    };
    let flags = if arguments.flag("ignore_case")? {
        "gi"
    } else {
        "g"
    };
    let d = DELIMITER;
    Ok(format!("s{d}{pattern}{d}{replacement}{d}{flags}"))
}

/// Parse the `start,end,length` lines written by `=`.
fn parse_offsets(output: &[u8]) -> Vec<(usize, usize)> {
    let number = |field: Option<&str>| field.and_then(|n| n.parse().ok());
    String::from_utf8_lossy(output)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split(',');
            Some((number(fields.next())?, number(fields.next())?))
        })
        .collect()
}

/// Write the lines touched by `matches`, numbered, with context around them.
fn show_matches(text: &[u8], matches: &[(usize, usize)], context: usize, out: &mut String) {
    let line_start = |at: usize| memchr::memrchr(b'\n', &text[..at]).map_or(0, |n| n + 1);
    let line_end =
        |at: usize| memchr::memchr(b'\n', &text[at..]).map_or(text.len(), |n| at + n + 1);
    // Next line to write, and its number.
    let (mut at, mut number) = (0, 1);
    let mut after = 0;
    let line = |from: usize, number: usize, mark: char, out: &mut String| {
        let end = line_end(from);
        let content = text[from..end]
            .strip_suffix(b"\n")
            .unwrap_or(&text[from..end]);
        let _ = write!(out, "{number}{mark}");
        if content.len() > MAX_LINE {
            let shown = String::from_utf8_lossy(&content[..MAX_LINE]);
            let _ = writeln!(out, "{shown}... [{} more bytes]", content.len() - MAX_LINE);
        } else {
            let _ = writeln!(out, "{}", String::from_utf8_lossy(content));
        }
        end
    };
    for (i, &(start, end)) in matches.iter().enumerate() {
        // Context after the previous match, up to this one.
        while after > 0 && at < line_start(start) {
            at = line(at, number, '-', out);
            number += 1;
            after -= 1;
        }
        let mut from = line_start(start);
        for _ in 0..context {
            if from <= at {
                break;
            }
            from = line_start(from - 1);
        }
        if from > at {
            if i > 0 && context > 0 {
                out.push_str("--\n");
            }
            number += memchr::memchr_iter(b'\n', &text[at..from]).count();
            at = from;
        }
        while at < line_start(start) {
            at = line(at, number, '-', out);
            number += 1;
        }
        // The matched lines; none if an earlier match was on the same line.
        while at < text.len() && (at < end || at == line_start(start)) {
            at = line(at, number, ':', out);
            number += 1;
        }
        after = context;
        if out.len() > MAX_OUTPUT {
            return;
        }
    }
    while after > 0 && at < text.len() {
        at = line(at, number, '-', out);
        number += 1;
        after -= 1;
    }
}

/// Decode output for the model, cutting it off at a line break if it is long.
fn limit_text(output: &[u8]) -> String {
    if output.len() <= MAX_OUTPUT {
        return String::from_utf8_lossy(output).into_owned();
    }
    let end = memchr::memrchr(b'\n', &output[..MAX_OUTPUT]).map_or(MAX_OUTPUT, |n| n + 1);
    let mut text = String::from_utf8_lossy(&output[..end]).into_owned();
    text.push_str("[output truncated: narrow the program or the paths]\n");
    text
}

/// Problems that did not stop a tool but that the model should know about.
#[derive(Default)]
struct Notes {
    problems: Vec<String>,
    /// One of them is about a file the model asked for by name.
    named_file_failed: bool,
}

impl Notes {
    fn add(&mut self, error: &anyhow::Error) {
        self.problems.push(format!("{error:#}"));
    }

    fn append_to(&self, mut text: String) -> String {
        for note in self.problems.iter().take(10) {
            let _ = writeln!(text, "note: {note}");
        }
        if self.problems.len() > 10 {
            let _ = writeln!(text, "note: and {} more problems", self.problems.len() - 10);
        }
        text
    }
}

/// A tool's arguments. Accepts what models commonly get slightly wrong: one
/// string where a list belongs, and numbers or booleans in quotes.
struct Arguments<'v>(&'v Map<String, Value>);

impl<'v> Arguments<'v> {
    fn new(arguments: &'v Value, schema: &Value) -> Result<Self> {
        let Some(arguments) = arguments.as_object() else {
            bail!("arguments must be an object");
        };
        let known = schema["properties"]
            .as_object()
            .expect("every schema has them");
        for name in arguments.keys() {
            if !known.contains_key(name) {
                let known: Vec<_> = known.keys().map(String::as_str).collect();
                bail!("unknown argument '{name}'; expected {}", known.join(", "));
            }
        }
        Ok(Self(arguments))
    }

    fn get(&self, name: &str) -> Option<&'v Value> {
        self.0.get(name).filter(|value| !value.is_null())
    }

    fn has(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    fn text(&self, name: &str) -> Result<Option<&'v str>> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let text = value
            .as_str()
            .with_context(|| format!("`{name}` must be a string"))?;
        Ok(Some(text))
    }

    fn required(&self, name: &str) -> Result<&'v str> {
        self.text(name)?
            .with_context(|| format!("`{name}` is required"))
    }

    fn flag(&self, name: &str) -> Result<bool> {
        match self.get(name) {
            None => Ok(false),
            Some(Value::Bool(flag)) => Ok(*flag),
            Some(Value::String(text)) if text == "true" => Ok(true),
            Some(Value::String(text)) if text == "false" => Ok(false),
            Some(_) => bail!("`{name}` must be true or false"),
        }
    }

    fn number(&self, name: &str) -> Result<Option<usize>> {
        let Some(value) = self.get(name) else {
            return Ok(None);
        };
        let number = match value {
            Value::String(text) => text.parse().ok(),
            value => value.as_u64(),
        };
        let number = number.with_context(|| format!("`{name}` must be a whole number"))?;
        Ok(Some(usize::try_from(number)?))
    }

    fn strings(&self, name: &str) -> Result<Vec<String>> {
        let strings = match self.get(name) {
            None => Some(Vec::new()),
            Some(Value::String(one)) => Some(vec![one.clone()]),
            Some(Value::Array(many)) => many
                .iter()
                .map(|item| item.as_str().map(str::to_owned))
                .collect(),
            Some(_) => None,
        };
        strings.with_context(|| format!("`{name}` must be a list of strings"))
    }
}
