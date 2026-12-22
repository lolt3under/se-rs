mod cli;

use anyhow::{Context, Result, anyhow, bail};
use clap::Parser as _;
use se_rs::files::{self, Edits, Failure, Target, Walk};
use se_rs::{MmapSource, Options, Outcome, Session, WatchEvent};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const MAN_PAGE: &[u8] = include_bytes!("../man/se.1");

/// Usage and runtime errors, as in grep: 1 is reserved for "nothing selected".
const FAILURE: u8 = 2;

fn main() -> ExitCode {
    restore_sigpipe();
    let args = cli::Cli::parse();
    match run(args) {
        Ok(status) => ExitCode::from(status),
        Err(error) => {
            report(&error);
            ExitCode::from(FAILURE)
        }
    }
}

fn report(error: &anyhow::Error) {
    // `eprintln!` panics when stderr is closed; there is nobody left to tell.
    let _ = writeln!(std::io::stderr(), "se: {error:#}");
}

/// Rust starts with SIGPIPE ignored. Restore the default so that
/// `se ... | head` ends when `head` does, like every other filter.
fn restore_sigpipe() {
    #[cfg(unix)]
    // SAFETY: called before any other thread exists; SIG_DFL is always valid.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

/// Large inputs are mapped. If another process truncates one, touching the
/// missing part raises SIGBUS; say so instead of dying with "Bus error".
#[cfg(unix)]
fn report_truncated_input() {
    extern "C" fn handler(_: libc::c_int) {
        const MESSAGE: &[u8] = b"se: an input file was truncated while it was being read\n";
        // SAFETY: write and _exit are async-signal-safe.
        unsafe {
            libc::write(libc::STDERR_FILENO, MESSAGE.as_ptr().cast(), MESSAGE.len());
            libc::_exit(FAILURE.into());
        }
    }
    // SAFETY: a zeroed sigaction is valid, and the handler only makes
    // async-signal-safe calls. Without SA_ONSTACK a stack overflow, which macOS
    // also reports as SIGBUS, cannot reach the handler and be misreported.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handler as *const () as usize;
        libc::sigaction(libc::SIGBUS, &action, std::ptr::null_mut());
    }
}

fn run(mut args: cli::Cli) -> Result<u8> {
    if args.print_man {
        let mut out = stdout()?;
        out.write_all(MAN_PAGE).context("cannot write output")?;
        return Ok(0);
    }
    if let Some(directory) = args.install_man.as_ref() {
        install_man_page(directory.as_deref())?;
        return Ok(0);
    }

    if args.mcp {
        se_rs::mcp::serve(&args.operands, args.read_only)?;
        return Ok(0);
    }
    #[cfg(unix)]
    report_truncated_input();

    let program = match &args.program_file {
        Some(path) => String::from_utf8(MmapSource::open(path)?.as_slice().to_vec())
            .with_context(|| format!("'{}' is not UTF-8", path.display()))?,
        None => args
            .operands
            .remove(0)
            .into_os_string()
            .into_string()
            .map_err(|_| anyhow!("the program is not UTF-8"))?,
    };
    let options = Options {
        variables: args.variables,
        ..Options::default()
    };

    if args.watch {
        let [path] = args.operands.as_slice() else {
            bail!("-w needs exactly one file");
        };
        if is_stdin(path) {
            bail!("-w cannot watch standard input");
        }
        return watch(&program, &options, path);
    }
    if let Some(suffix) = &args.in_place {
        if args.operands.is_empty() || args.operands.iter().any(|p| is_stdin(p)) {
            bail!(
                "in-place edit (-i) requires at least one file{}",
                if args.recursive { " or directory" } else { "" }
            );
        }
        if suffix.contains('/') {
            bail!("the -i backup suffix may not contain '/'");
        }
    }

    let options = Options {
        locations: args.locations || args.recursive,
        ..options
    };
    let edits = match args.in_place {
        Some(suffix) => Edits::Write { suffix },
        None if args.diff => Edits::Diff,
        None => Edits::Print,
    };
    let mut failed = false;
    let mut skip = |error: anyhow::Error| {
        report(&error);
        failed = true;
    };
    let mut targets = Vec::new();
    if args.recursive {
        let walk = Walk {
            globs: args.glob,
            hidden: args.hidden,
            no_ignore: args.no_ignore,
        };
        if args.operands.is_empty() {
            args.operands.push(PathBuf::from("."));
        }
        for path in &args.operands {
            targets.extend(walk.files(path, &mut skip)?);
        }
    } else {
        targets.extend(args.operands.into_iter().map(|path| Target {
            path,
            discovered: false,
        }));
    }

    let exit_status = args.exit_status;
    let use_stdin = targets.is_empty() && !args.recursive;
    let outcome = se_rs::with_stack(|| -> Result<Outcome> {
        let mut session = Session::new(&program, &options, Box::new(stdout()?))?;
        session.begin()?;
        if use_stdin {
            if session.wants_input() {
                run_stdin(&mut session, &edits).map_err(Failure::into_error)?;
            }
            return session.finish();
        }
        // Workers hold each file's output in memory, which a walk of source
        // files can afford but a few huge logs on the command line cannot.
        let holds_output = !args.recursive && edits == Edits::Print;
        let parallel = targets.len() > 1
            && !holds_output
            && !session.is_stateful()
            && !targets.iter().any(|t| is_stdin(&t.path))
            && !(matches!(edits, Edits::Write { .. }) && has_duplicates(&targets));
        if parallel {
            let selected = run_parallel(&program, &options, &targets, &edits, &mut skip)?;
            let mut outcome = session.finish()?;
            outcome.selected |= selected;
            return Ok(outcome);
        }
        for target in &targets {
            if !session.wants_input() {
                break;
            }
            let result = if is_stdin(&target.path) {
                run_stdin(&mut session, &edits)
            } else {
                files::process(&mut session, target, &edits)
            };
            match result {
                Ok(()) => {}
                // As in grep, sed, and awk: report it and go on.
                Err(Failure::File(error)) => {
                    session.flush()?; // keep the diagnostic after earlier output
                    skip(error);
                }
                Err(Failure::Program(error)) => return Err(error),
            }
        }
        session.finish()
    })?;
    Ok(match outcome.exit_status {
        _ if failed => FAILURE,
        Some(status) => status as u8,
        None if exit_status && !outcome.selected => 1,
        None => 0,
    })
}

/// Whether two targets are the same file, which two threads must not edit.
fn has_duplicates(targets: &[Target]) -> bool {
    let mut seen = HashSet::new();
    targets
        .iter()
        .filter_map(|t| t.path.canonicalize().ok())
        .any(|path| !seen.insert(path))
}

fn run_stdin(session: &mut Session, edits: &Edits) -> Result<(), Failure> {
    let source = MmapSource::from_stdin().map_err(Failure::File)?;
    match edits {
        Edits::Diff => session.diff(source.as_slice(), b"stdin")?,
        _ => session.transform(source.as_slice(), b"")?,
    }
    Ok(())
}

/// Returns whether anything was printed or edited.
fn run_parallel(
    program: &str,
    options: &Options,
    targets: &[Target],
    edits: &Edits,
    skip: &mut (dyn FnMut(anyhow::Error) + Send),
) -> Result<bool> {
    let mut out = std::io::BufWriter::with_capacity(1 << 16, stdout()?);
    let mut selected = false;
    let mut result = Ok(());
    let work = |session: &mut Session, target: &Target| files::process(session, target, edits);
    files::process_parallel(program, options, targets, work, |file| {
        selected |= file.selected;
        result = out.write_all(&file.output).context("cannot write output");
        match file.result {
            Err(Failure::File(error)) if result.is_ok() => {
                result = out.flush().context("cannot write output");
                skip(error);
            }
            Err(Failure::Program(error)) if result.is_ok() => result = Err(error),
            _ => {}
        }
        result.is_ok()
    })?;
    result?;
    out.flush().context("cannot write output")?;
    Ok(selected)
}

fn is_stdin(path: &Path) -> bool {
    path.as_os_str() == OsStr::new("-")
}

/// Standard output without the line buffering of `std::io::Stdout`; the session
/// does its own buffering.
fn stdout() -> Result<File> {
    #[cfg(unix)]
    let stdout = {
        use std::os::fd::AsFd;
        std::io::stdout().as_fd().try_clone_to_owned()
    };
    #[cfg(windows)]
    let stdout = {
        use std::os::windows::io::AsHandle;
        std::io::stdout().as_handle().try_clone_to_owned()
    };
    Ok(File::from(stdout.context("cannot open standard output")?))
}

fn default_man_dir() -> Result<PathBuf> {
    let from_env = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    if let Some(data_home) = from_env("XDG_DATA_HOME") {
        return Ok(PathBuf::from(data_home).join("man/man1"));
    }
    if let Some(home) = from_env("HOME") {
        return Ok(PathBuf::from(home).join(".local/share/man/man1"));
    }
    bail!("cannot choose a manual directory: set XDG_DATA_HOME, HOME, or pass --install-man=DIR")
}

fn install_man_page(directory: Option<&Path>) -> Result<()> {
    let directory = match directory {
        Some(path) => path.to_path_buf(),
        None => default_man_dir()?,
    };
    let destination = directory.join("se.1");
    std::fs::create_dir_all(&directory)
        .map_err(anyhow::Error::from)
        .and_then(|()| {
            let set_mode = |file: &File| {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    file.set_permissions(std::fs::Permissions::from_mode(0o644))?;
                }
                let _ = file;
                Ok(())
            };
            files::write_atomically(&destination, MAN_PAGE, set_mode, || Ok(()))
        })
        .with_context(|| format!("cannot install the manual as '{}'", destination.display()))?;
    writeln!(stdout()?, "{}", destination.display()).context("cannot write output")
}

/// Re-run the program over `path` whenever it changes. Each run starts from a
/// fresh program state, so awk totals describe the file as it is now.
fn watch(program: &str, options: &Options, path: &Path) -> Result<u8> {
    let once = || -> Result<()> {
        se_rs::with_stack(|| {
            let mut session = Session::new(program, options, Box::new(stdout()?))?;
            session.begin()?;
            if session.wants_input() {
                let source = MmapSource::open(path)?;
                session.transform(source.as_slice(), path.as_os_str().as_encoded_bytes())?;
            }
            session.finish()?;
            Ok(())
        })
    };
    // Reject a malformed program now rather than on the first change.
    se_rs::with_stack(|| Session::new(program, options, Box::new(std::io::sink())).map(drop))?;

    se_rs::run_watch_loop(path, |event| {
        if let WatchEvent::Interrupted = event {
            eprintln!("\nse: interrupted");
            return Ok(false);
        }
        if let Err(error) = once() {
            report(&error);
        }
        Ok(true)
    })?;
    Ok(0)
}
