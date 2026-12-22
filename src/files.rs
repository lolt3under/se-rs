//! Named files: reading, replacing, walking directories, and running a program
//! over many of them.

use crate::{MmapSource, Options, Session};
use anyhow::{Context, Result, bail};
use std::cell::RefCell;
use std::fs::{File, Metadata};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc;

/// How much of a file is checked for NUL to decide that it is binary.
const BINARY_PROBE: usize = 8000;

/// A file's contents, and what the file looked like when they were read.
pub struct Input {
    pub source: MmapSource,
    metadata: Metadata,
}

impl Input {
    pub fn open(path: &Path) -> Result<Self> {
        let read = || -> Result<Self> {
            let file = File::open(path)?;
            let metadata = file.metadata()?;
            Ok(Self {
                source: MmapSource::from_file(file)?,
                metadata,
            })
        };
        read().with_context(|| format!("failed to open '{}'", path.display()))
    }

    /// Like [`open`](Self::open), but copy the file into memory, where nothing
    /// outside this process can change it. Fails if it is larger than `limit`.
    pub fn load(path: &Path, limit: u64) -> Result<Self> {
        let load = || -> Result<Self> {
            let file = File::open(path)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() {
                bail!("not a regular file");
            }
            let mut bytes = Vec::with_capacity(metadata.len().min(limit) as usize + 1);
            file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
            if bytes.len() as u64 > limit {
                bail!("larger than {} MiB", limit >> 20);
            }
            Ok(Self {
                source: MmapSource::Buffered(bytes),
                metadata,
            })
        };
        load().with_context(|| format!("failed to open '{}'", path.display()))
    }

    pub fn as_slice(&self) -> &[u8] {
        self.source.as_slice()
    }

    pub fn looks_binary(&self) -> bool {
        let text = self.as_slice();
        memchr::memchr(0, &text[..text.len().min(BINARY_PROBE)]).is_some()
    }

    /// Whether `path` still names the file that was read, unmodified since.
    fn is_current(&self, path: &Path) -> bool {
        let Ok(now) = path.metadata() else {
            return false;
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if (now.dev(), now.ino()) != (self.metadata.dev(), self.metadata.ino()) {
                return false;
            }
        }
        now.len() == self.metadata.len()
            && match (now.modified(), self.metadata.modified()) {
                (Ok(now), Ok(then)) => now == then,
                _ => true,
            }
    }
}

/// Replace a file with `contents` by writing a sibling temporary file and
/// renaming it, so a crash can never leave a truncated original. `suffix`, if
/// not empty, names a backup, written the same way so that it cannot be sent
/// through a symlink someone else placed at its name.
///
/// Fails, changing nothing, if the file was modified after `input` was read.
pub fn replace(path: &Path, input: &Input, suffix: &str, contents: &[u8]) -> Result<()> {
    // Resolve symlinks first: renaming over the link itself would leave the
    // real file unedited and turn the link into a copy.
    let target = path
        .canonicalize()
        .with_context(|| format!("cannot resolve '{}'", path.display()))?;
    if !input.metadata.is_file() {
        bail!(
            "cannot edit '{}' in place: not a regular file",
            path.display()
        );
    }
    let check = || -> Result<()> {
        if !input.is_current(&target) {
            bail!("the file changed while it was being edited; nothing was written");
        }
        Ok(())
    };
    let attributes = |file: &File| copy_attributes(&target, &input.metadata, file);
    if !suffix.is_empty() {
        let mut backup = path.as_os_str().to_owned();
        backup.push(suffix);
        write_atomically(Path::new(&backup), input.as_slice(), attributes, check)
            .with_context(|| format!("cannot write backup '{}'", Path::new(&backup).display()))?;
    }
    write_atomically(&target, contents, attributes, check)
        .with_context(|| format!("cannot replace '{}'", path.display()))
}

/// Give `to` the owner, extended attributes, ACL, and mode of `from`.
fn copy_attributes(from: &Path, metadata: &Metadata, to: &File) -> Result<()> {
    #[allow(unused_mut)]
    let mut permissions = metadata.permissions();
    // Ownership first: chown clears set-ID bits. Only root can give a file
    // away; when that fails the new owner must not inherit those bits.
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt, fchown};
        if fchown(to, Some(metadata.uid()), Some(metadata.gid())).is_err() {
            permissions.set_mode(permissions.mode() & 0o1777);
        }
    }
    crate::platform::copy_extended_attributes(&File::open(from)?, to)
        .context("cannot copy extended attributes")?;
    to.set_permissions(permissions)?;
    Ok(())
}

/// Write `contents` beside `target` and rename it into place. `check` runs last,
/// just before the rename.
pub fn write_atomically(
    target: &Path,
    contents: &[u8],
    prepare: impl FnOnce(&File) -> Result<()>,
    check: impl FnOnce() -> Result<()>,
) -> Result<()> {
    let directory = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
    temporary.write_all(contents)?;
    prepare(temporary.as_file())?;
    temporary.as_file().sync_all()?;
    check()?;
    temporary.persist(target)?;
    // Make the rename itself durable. Some filesystems cannot sync a directory.
    if let Ok(directory) = File::open(directory) {
        let _ = directory.sync_all();
    }
    Ok(())
}

/// Which files a directory walk visits. `.git` is never entered.
#[derive(Clone, Debug, Default)]
pub struct Walk {
    /// `*.rs` keeps matching files; `!*.rs` drops them.
    pub globs: Vec<String>,
    /// Include dot files.
    pub hidden: bool,
    /// Do not honour `.gitignore` and `.ignore`.
    pub no_ignore: bool,
}

/// A file to process.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    pub path: PathBuf,
    /// Found by a walk rather than named by the user; binary ones are skipped.
    pub discovered: bool,
}

impl Walk {
    /// Files under `path` in a stable order, or `path` itself if it is a file.
    /// Unreadable directories are passed to `report`.
    pub fn files(&self, path: &Path, mut report: impl FnMut(anyhow::Error)) -> Result<Vec<Target>> {
        if !path.is_dir() {
            return Ok(vec![Target {
                path: path.to_owned(),
                discovered: false,
            }]);
        }
        let mut globs = ignore::overrides::OverrideBuilder::new(path);
        for glob in &self.globs {
            globs
                .add(glob)
                .with_context(|| format!("invalid glob '{glob}'"))?;
        }
        let (send, receive) = mpsc::channel();
        ignore::WalkBuilder::new(path)
            .overrides(globs.build()?)
            .hidden(!self.hidden)
            .ignore(!self.no_ignore)
            .git_ignore(!self.no_ignore)
            .git_global(!self.no_ignore)
            .git_exclude(!self.no_ignore)
            .parents(!self.no_ignore)
            .filter_entry(|entry| entry.file_name() != ".git")
            .build_parallel()
            .run(|| {
                let send = send.clone();
                Box::new(move |entry| {
                    let found = match entry {
                        Ok(entry) if entry.file_type().is_some_and(|t| t.is_file()) => {
                            Ok(entry.into_path())
                        }
                        Ok(_) => return ignore::WalkState::Continue,
                        Err(error) => Err(error),
                    };
                    let _ = send.send(found);
                    ignore::WalkState::Continue
                })
            });
        drop(send);
        let mut files = Vec::new();
        for found in receive {
            match found {
                Ok(path) => files.push(Target {
                    path: path.strip_prefix("./").map(Path::to_owned).unwrap_or(path),
                    discovered: true,
                }),
                Err(error) => report(error.into()),
            }
        }
        files.sort_unstable();
        Ok(files)
    }
}

/// What to do with the edits a program makes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Edits {
    /// Print the edited document.
    Print,
    /// Print a unified diff.
    Diff,
    /// Rewrite the file, keeping a backup if the suffix is not empty.
    Write { suffix: String },
}

/// Result of processing one file.
pub struct Report<T> {
    /// What the program printed for this file.
    pub output: Vec<u8>,
    /// `None` for what a stateful program printed after the last file.
    pub result: Result<Option<T>, Failure>,
    pub selected: bool,
}

/// Process one file with `session`, whose output goes wherever it was created
/// to send it.
pub fn process(session: &mut Session, target: &Target, edits: &Edits) -> Result<(), Failure> {
    let path = target.path.as_path();
    let input = Input::open(path).map_err(Failure::File)?;
    if target.discovered && input.looks_binary() {
        return Ok(());
    }
    let name = path.as_os_str().as_encoded_bytes();
    match edits {
        Edits::Print => session.transform(input.as_slice(), name)?,
        Edits::Diff => session.diff(input.as_slice(), name)?,
        Edits::Write { suffix } => {
            if let Some(edited) = session.edit(input.as_slice(), name)? {
                if edited != input.as_slice() {
                    replace(path, &input, suffix, &edited).map_err(Failure::File)?;
                }
            }
        }
    }
    Ok(())
}

/// Why a file was not processed.
#[derive(Debug)]
pub enum Failure {
    /// This file only: go on with the next one.
    File(anyhow::Error),
    /// The program failed; stop.
    Program(anyhow::Error),
}

impl Failure {
    pub fn into_error(self) -> anyhow::Error {
        match self {
            Self::File(error) | Self::Program(error) => error,
        }
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self::Program(error)
    }
}

/// Run a program over `targets`, calling `work` for each on several threads, or
/// on one if the program carries state from file to file. `emit` gets the
/// reports in the order of `targets`, on this thread, and returns false to stop.
pub fn process_parallel<T: Send>(
    program: &str,
    options: &Options,
    targets: &[Target],
    work: impl Fn(&mut Session, &Target) -> Result<T, Failure> + Sync,
    mut emit: impl FnMut(Report<T>) -> bool,
) -> Result<()> {
    let stateful = crate::with_stack(|| {
        Session::new(program, options, Box::new(std::io::sink())).map(|s| s.is_stateful())
    })?;
    let threads = if stateful {
        1
    } else {
        std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(targets.len())
    };
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    // Bounded, so that a slow reader does not leave results piling up.
    let (send, receive) = mpsc::sync_channel(4 * threads.max(1));
    std::thread::scope(|scope| {
        for _ in 0..threads {
            let (send, next, stop, work) = (send.clone(), &next, &stop, &work);
            scope.spawn(move || {
                crate::with_stack(|| {
                    // Rc-based state is not shared: each worker parses its own.
                    let output = Rc::new(RefCell::new(Vec::new()));
                    let sink = Box::new(crate::Captured(Rc::clone(&output)));
                    let mut session = match Session::new(program, options, sink) {
                        Ok(session) => session,
                        Err(_) => return, // reported above
                    };
                    let mut begun = session.begin();
                    while !stop.load(Ordering::Relaxed) && session.wants_input() {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(target) = targets.get(index) else {
                            break;
                        };
                        let mut result = std::mem::replace(&mut begun, Ok(()))
                            .map_err(Failure::Program)
                            .and_then(|()| work(&mut session, target));
                        if let (Err(error), true) = (session.flush(), result.is_ok()) {
                            result = Err(Failure::Program(error));
                        }
                        let report = Report {
                            output: output.take(),
                            selected: session.take_selected(),
                            result: result.map(Some),
                        };
                        if send.send((index, report)).is_err() {
                            return;
                        }
                    }
                    if stateful {
                        let finished = begun.and_then(|()| session.finish().map(drop));
                        let output = output.take();
                        let report = Report {
                            selected: !output.is_empty(),
                            output,
                            result: finished.map(|()| None).map_err(Failure::Program),
                        };
                        let _ = send.send((usize::MAX, report));
                    }
                });
            });
        }
        drop(send);
        let mut waiting = std::collections::BTreeMap::new();
        let mut wanted = 0;
        'receive: for (index, report) in &receive {
            waiting.insert(index, report);
            while let Some(report) = waiting.remove(&wanted) {
                wanted += 1;
                if !emit(report) {
                    stop.store(true, Ordering::Relaxed);
                    waiting.clear();
                    break 'receive;
                }
            }
        }
        drop(receive); // releases workers blocked on a full channel
        for report in waiting.into_values() {
            if !emit(report) {
                break;
            }
        }
    });
    Ok(())
}
