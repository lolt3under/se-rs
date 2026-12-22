//! Edge cases of the binary: files, streams, exit statuses, odd bytes, and
//! regressions that needed exact inputs. Language basics are in `cli.rs`.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn se() -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_se"));
    command.stdin(Stdio::null());
    command
}

fn pipe(args: &[&str], input: &[u8]) -> Output {
    let mut child = se()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The child may exit without reading everything.
    let _ = child.stdin.take().unwrap().write_all(input);
    child.wait_with_output().unwrap()
}

/// Output of a run that must succeed.
#[track_caller]
fn ok(program: &str, input: impl AsRef<[u8]>) -> String {
    let out = pipe(&[program], input.as_ref());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{program}: {stderr}");
    assert_eq!(stderr, "", "{program}");
    out.stdout.escape_ascii().to_string().replace("\\n", "\n")
}

/// Message of a run that must fail cleanly (status 2, no crash).
#[track_caller]
fn error(program: &str, input: impl AsRef<[u8]>) -> String {
    // Linux limits one argument to 128 KiB; longer programs go in a file.
    let file = tempfile::NamedTempFile::new().unwrap();
    let out = if program.len() > 100_000 {
        fs::write(file.path(), program).unwrap();
        pipe(&["-f", file.path().to_str().unwrap()], input.as_ref())
    } else {
        pipe(&[program], input.as_ref())
    };
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    assert_eq!(
        out.status.code(),
        Some(2),
        "{}: {stderr}",
        &program[..program.len().min(200)]
    );
    assert!(stderr.starts_with("se: "), "{stderr}");
    stderr
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }
    fn file(&self, name: &str, content: impl AsRef<[u8]>) -> PathBuf {
        let path = self.path(name);
        fs::write(&path, content).unwrap();
        path
    }
}

#[track_caller]
fn on_files(args: &[&str], files: &[&Path]) -> (String, String, Option<i32>) {
    let out = se().args(args).args(files).output().unwrap();
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.code(),
    )
}

// ------------------------------------------------------------ substitution

#[test]
fn empty_matches_follow_sed() {
    assert_eq!(ok("s/b*/X/g", "abc"), "XaXcX");
    assert_eq!(ok("s/x*/-/g", "abc"), "-a-b-c-");
    assert_eq!(ok("s/b*/X/2", "abc"), "aXc");
    assert_eq!(ok("s/x*/-/g", "\u{e9}a"), "-\\xc3\\xa9-a-");
}

#[test]
fn chained_substitutions_see_earlier_results() {
    assert_eq!(ok("{ s/a/b/ s/b/c/g }", "ab"), "cc");
    assert_eq!(ok("s/a/xx/g s/x+/<$0>/g", "aba"), "<xx>b<xx>");
    assert_eq!(ok(r"x/.*\n?/ { s/a/b/ s/^b/^/ }", "a\nca\n"), "^\ncb\n");
}

#[test]
fn later_change_wins_over_earlier_substitution() {
    assert_eq!(ok(r"x/.*\n?/ { s/a/b/ c/X\n/ }", "a\nz\n"), "X\nX\n");
}

#[test]
fn case_conversion_in_replacements() {
    assert_eq!(ok(r"s/(\w+) (\w+)/\U$1\E \u$2/", "ab cd ef"), "AB Cd ef");
    assert_eq!(ok(r"s/\w+/\u\L$0/g", "ABC dEF"), "Abc Def");
    assert_eq!(ok(r"s/.*/\U$0/", "é"), "\\xc3\\x89");
}

#[test]
fn occurrence_numbers_do_not_overflow() {
    assert_eq!(ok("s/a/b/99999999999999999999999999", "a"), "a");
}

#[test]
fn substitution_on_an_empty_document() {
    assert_eq!(ok("s/^/X/", ""), "X");
    assert_eq!(ok(r"x/.*\n?/ { s/^/X/ }", ""), "", "no lines, as in sed");
}

#[test]
fn dot_all_flag_is_not_mistaken_for_line_splitting() {
    // With `s`, `.` crosses newlines, so there is one view, not one per line.
    assert_eq!(ok(r"x/.*\n?/s g/b/ p", "a\nb\nc\n"), "a\nb\nc\n");
    assert_eq!(ok(r"x/.*\n?/ g/b/ p", "a\nb\nc\n"), "b\n");
}

// -------------------------------------------------------- generated views

#[test]
fn commands_that_need_the_source_reject_generated_views() {
    for program in [
        "x/a/ r/,/ c/z/",
        "x/a/ c/zz/ s/zz/y/",
        "x/a/ r/,/ + p",
        "x/a/ c/zz/ =",
        // An empty result can share its address with the end of the input.
        "c// s/x*/y/",
        "x/a/ r// =",
        r"x/a/ c/q\n/ x/.*\n/ =",
        "x/a/ c/qrq/ y/r/ =",
        "x/a/ c/(q)/ - =",
    ] {
        assert!(error(program, "aaa").contains("generated"), "{program}");
    }
}

#[test]
fn prints_and_offsets_interleave() {
    assert_eq!(ok("x/a|b/ p =", "ab"), "a\n0,1,1\nb\n1,2,1\n");
}

// ------------------------------------------------------------- odd bytes

#[test]
fn invalid_utf8_and_nul_pass_through() {
    let input = b"caf\xe9 a\0b\n\xff\xfe\n";
    assert_eq!(pipe(&[r"x/.*\n?/ p"], input).stdout, input);
    assert_eq!(pipe(&["s/a/a/g"], input).stdout, input);
    assert_eq!(ok("s/b/B/", b"\xe9\0b"), "\\xe9\\x00B");
    assert_eq!(ok(r"x/.*\n?/ @{ print $1 }", b"caf\xe9 x\n"), "caf\\xe9\n");
}

#[test]
fn hex_escapes_reach_raw_bytes() {
    assert_eq!(ok(r"s/(?-u:\xE9)/e/", b"caf\xe9"), "cafe");
    assert_eq!(ok(r"c/\x41\xff/", "z"), "A\\xff");
}

#[test]
fn empty_input_is_quiet() {
    for program in ["p", r"x/.*\n?/ p", "s/a/b/", "x/a/ =", "@{ print }", "+ p"] {
        let out = pipe(&[program], b"");
        assert!(out.status.success(), "{program}");
        assert!(out.stdout.len() <= 1, "{program}");
    }
}

#[test]
fn unterminated_last_line() {
    assert_eq!(ok(r"x/.*\n?/ p", "a\nb"), "a\nb\n");
    assert_eq!(ok(r"x/.*\n/ p", "a\nb"), "a\n");
    assert_eq!(ok(r"x/.*\n?/ { s/$/!/ }", "a\nb"), "a!\nb!");
    assert_eq!(
        ok(r"x/.*\n/ { s/a/!/ }", "a\na"),
        "!\na",
        "the tail is not a line"
    );
}

// ------------------------------------------------------- hostile programs

#[test]
fn deep_nesting_is_an_error_not_a_crash() {
    assert!(error(&"{".repeat(100_000), "x").contains("nested"));
    let parens = format!("@{{ x = {}1{} }}", "(".repeat(100_000), ")".repeat(100_000));
    assert!(error(&parens, "x").contains("nested"));
    assert!(error(&format!("@{{ x = {}1 }}", "-".repeat(100_000)), "x").contains("awk"));
    let block = format!("{}p{}", "{ ".repeat(150), " }".repeat(150));
    assert_eq!(ok(&block, "x"), "x\n");
}

#[test]
fn long_operator_chains_work() {
    let sum = vec!["1"; 20_000].join("+");
    assert_eq!(ok(&format!("@{{ print {sum} }}"), "x"), "20000\n");
}

#[test]
fn huge_awk_requests_are_errors() {
    error("@{ printf \"%99999999999d\", 1 }", "x");
    error("@{ NF = 1e18 }", "x");
    error("@{ $1e18 = 1 }", "x");
    error("@{ $(-1) = 1 }", "x");
    error("@{ x = \"ab\"; while (1) x = x x }", "x");
    assert!(error("@{ function f(n) { return f(n + 1) } { f(0) } }", "x").contains("deeply"));
}

#[test]
fn malformed_programs_are_errors() {
    for program in [
        "x/a",
        "s/a/b",
        "x/(/",
        "{ p",
        "p }",
        "@{ print",
        "q",
        "~x/a/",
        "c/a",
        "@{ print > \"f\" }",
        "@{ getline }",
        "@{ \"ls\" | getline }",
        "@{ f(1) }",
        "@{ return }",
        "@{ sub(/a/, \"b\", 3) }",
    ] {
        error(program, "a");
    }
}

// ----------------------------------------------------------------- files

#[test]
fn missing_file_is_reported_and_the_rest_still_run() {
    let dir = Dir::new();
    let (a, b) = (dir.file("a", "a\n"), dir.file("b", "b\n"));
    let (out, err, code) = on_files(&["p"], &[&a, &dir.path("missing"), &b]);
    assert_eq!(out, "a\nb\n");
    assert!(err.contains("missing"), "{err}");
    assert_eq!(code, Some(2));
}

#[test]
fn directory_is_a_clear_error() {
    let dir = Dir::new();
    let (_, err, code) = on_files(&["p"], &[dir.0.path()]);
    assert!(err.to_lowercase().contains("directory"), "{err}");
    assert_eq!(code, Some(2));
}

#[test]
fn dash_reads_standard_input_between_files() {
    let dir = Dir::new();
    let a = dir.file("a", "a\n");
    let out = pipe(&["p", a.to_str().unwrap(), "-"], b"stdin\n");
    assert_eq!(out.stdout, b"a\nstdin\n");
}

#[test]
fn redirected_input_is_consumed_once() {
    let dir = Dir::new();
    let input = fs::File::open(dir.file("in", "a\n")).unwrap();
    let run = |args: &[&str]| {
        se().args(args)
            .stdin(input.try_clone().unwrap())
            .output()
            .unwrap()
    };
    assert_eq!(run(&[r"x/.*\n?/ p", "-", "-"]).stdout, b"a\n");
    // The next process sharing the descriptor starts where this one stopped.
    assert_eq!(run(&[r"x/.*\n?/ p"]).stdout, b"");
}

#[cfg(unix)]
#[test]
fn fifos_are_read_as_streams() {
    let dir = Dir::new();
    let fifo = dir.path("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    let writer = std::thread::spawn({
        let fifo = fifo.clone();
        move || fs::write(fifo, "a foo\nb\n").unwrap()
    });
    let (out, err, _) = on_files(&["/foo/"], &[&fifo]);
    writer.join().unwrap();
    assert_eq!((out.as_str(), err.as_str()), ("a foo\n", ""));
}

#[test]
fn program_file() {
    let dir = Dir::new();
    let program = dir.file("p.se", "# lines with a\nx/.*\\n?/ # split\n  g/a/\n  p\n");
    let input = dir.file("in", "a\nb\nca\n");
    let (out, err, _) = on_files(&["-f", program.to_str().unwrap()], &[&input]);
    assert_eq!((out.as_str(), err.as_str()), ("a\nca\n", ""));
}

#[test]
fn begin_and_end_run_once_over_all_files() {
    let dir = Dir::new();
    let (a, b) = (dir.file("a", "1\n2\n"), dir.file("b", "3\n"));
    let program = r#"x/.*\n?/ @{ BEGIN { print "begin" } { s += $1; print FILENAME ~ /[ab]$/, NR, FNR } END { print s } }"#;
    let (out, err, _) = on_files(&[program], &[&a, &b]);
    assert_eq!(err, "");
    assert_eq!(out, "begin\n1 1 1\n1 2 2\n1 3 1\n6\n");
}

#[test]
fn begin_only_program_reads_nothing() {
    let (out, _, code) = on_files(&["@{ BEGIN { print 6 * 7 } }"], &[]);
    assert_eq!((out.as_str(), code), ("42\n", Some(0)));
}

#[test]
fn awk_variables_from_the_command_line() {
    let args = [
        "-v",
        "n=10",
        "-v",
        r"sep=\t",
        r"x/.*\n?/ @{ BEGIN { OFS = sep } { print $1, $1 + n, n == 10.0 } }",
    ];
    let out = pipe(&args, b"1\n");
    assert_eq!(String::from_utf8_lossy(&out.stdout), "1\t11\t1\n");
    assert_eq!(
        pipe(&["-v", "1bad=2", "@{ print }"], b"").status.code(),
        Some(2)
    );
}

#[test]
fn awk_exit_status() {
    assert_eq!(pipe(&["@{ exit 3 }"], b"x").status.code(), Some(3));
    let out = pipe(
        &[r"x/.*\n?/ @{ NR == 2 { exit 4 } { print } END { print NR } }"],
        b"a\nb\nc\n",
    );
    assert_eq!(
        (out.stdout.as_slice(), out.status.code()),
        (&b"a\n2\n"[..], Some(4))
    );
}

#[test]
fn exit_status_option_works_like_grep() {
    let status = |program: &str| pipe(&["--exit-status", program], b"foo\n").status.code();
    assert_eq!(status("/foo/"), Some(0));
    assert_eq!(status("/bar/"), Some(1));
    assert_eq!(status("s/foo/x/"), Some(0));
    assert_eq!(status("s/bar/x/"), Some(1));
    assert_eq!(status("x/(/"), Some(2));
    assert_eq!(pipe(&["/bar/"], b"foo\n").status.code(), Some(0));
}

// -------------------------------------------------------------- in place

#[cfg(unix)]
#[test]
fn in_place_edits_through_a_symlink() {
    let dir = Dir::new();
    let real = dir.file("real", "old\n");
    let link = dir.path("link");
    std::os::unix::fs::symlink("real", &link).unwrap();
    let (_, err, code) = on_files(&["-i", "s/old/new/"], &[&link]);
    assert_eq!((err.as_str(), code), ("", Some(0)));
    assert!(link.symlink_metadata().unwrap().is_symlink());
    assert_eq!(fs::read(&real).unwrap(), b"new\n");
}

#[cfg(unix)]
#[test]
fn in_place_backup_does_not_follow_a_planted_symlink() {
    let dir = Dir::new();
    let (file, victim) = (dir.file("f", "old"), dir.file("victim", "precious"));
    std::os::unix::fs::symlink("victim", dir.path("f.bak")).unwrap();
    let (_, err, _) = on_files(&["-i=.bak", "s/old/new/"], &[&file]);
    assert_eq!(err, "");
    assert_eq!(fs::read(&victim).unwrap(), b"precious");
    assert_eq!(fs::read(dir.path("f.bak")).unwrap(), b"old");
    assert_eq!(fs::read(&file).unwrap(), b"new");
}

#[cfg(unix)]
#[test]
fn in_place_failure_does_not_stop_the_other_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Dir::new();
    let locked = dir.path("locked");
    fs::create_dir(&locked).unwrap();
    let (stuck, fine) = (dir.file("locked/f", "old"), dir.file("g", "old"));
    let mode = |mode| fs::set_permissions(&locked, fs::Permissions::from_mode(mode)).unwrap();
    mode(0o555);
    if fs::write(locked.join("probe"), "").is_ok() {
        mode(0o755);
        return; // root ignores permissions
    }
    let (_, err, code) = on_files(&["-i", "s/old/new/"], &[&stuck, &fine]);
    mode(0o755);
    assert!(err.contains("locked"), "{err}");
    assert_eq!(code, Some(2));
    assert_eq!(fs::read(&stuck).unwrap(), b"old");
    assert_eq!(fs::read(&fine).unwrap(), b"new");
}

#[cfg(unix)]
#[test]
fn in_place_keeps_mode_and_leaves_unchanged_files_alone() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    let dir = Dir::new();
    let (hit, miss) = (dir.file("hit", "old"), dir.file("miss", "none"));
    fs::set_permissions(&hit, fs::Permissions::from_mode(0o640)).unwrap();
    let inode = miss.metadata().unwrap().ino();
    let (_, err, _) = on_files(&["-i", "s/old/new/"], &[&hit, &miss]);
    assert_eq!(err, "");
    assert_eq!(hit.metadata().unwrap().permissions().mode() & 0o777, 0o640);
    assert_eq!(miss.metadata().unwrap().ino(), inode);
    assert_eq!(
        fs::read_dir(dir.0.path()).unwrap().count(),
        2,
        "temporary files left"
    );
}

#[test]
fn in_place_runtime_error_leaves_the_file_untouched() {
    let dir = Dir::new();
    let file = dir.file("f", "aaa\n");
    let (_, _, code) = on_files(&["-i", r"s/a/b/ @{ print 1 / 0 }"], &[&file]);
    assert_eq!(code, Some(2));
    assert_eq!(fs::read(&file).unwrap(), b"aaa\n");
}

// --------------------------------------------------------------- streams

#[cfg(unix)]
#[test]
fn stops_quietly_when_the_reader_goes_away() {
    use std::os::unix::process::ExitStatusExt;
    let dir = Dir::new();
    let big = dir.file("big", "line of text\n".repeat(2_000_000));
    let mut child = se()
        .arg(r"x/.*\n?/ p")
        .arg(&big)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = [0; 13];
    child
        .stdout
        .as_mut()
        .unwrap()
        .read_exact(&mut first)
        .unwrap();
    drop(child.stdout.take());
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.stderr, b"");
    assert_eq!(out.status.signal(), Some(13), "SIGPIPE, like other filters");
}

#[cfg(target_os = "linux")]
#[test]
fn full_disk_is_an_error() {
    let full = fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .unwrap();
    let status = se()
        .arg("@{ BEGIN { print 1 } }")
        .stdout(full)
        .stderr(Stdio::null())
        .status();
    assert_eq!(status.unwrap().code(), Some(2));
}

#[cfg(unix)]
#[test]
fn unwritable_output_is_an_error() {
    let dir = Dir::new();
    // A read-only descriptor makes every write fail with EBADF.
    let read_only = fs::File::open(dir.file("f", "")).unwrap();
    let out = se()
        .arg("@{ BEGIN { print 1 } }")
        .stdout(read_only)
        .stderr(Stdio::piped())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("write"));
}
