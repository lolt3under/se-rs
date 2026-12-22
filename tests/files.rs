//! Named files: replacing them safely, walking directories, diffs, locations,
//! and running over many files at once.

use se_rs::files::{self, Input, Target, Walk};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};

fn se(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_se"))
        .args(args)
        .current_dir(root)
        .output()
        .unwrap()
}

#[track_caller]
fn stdout(root: &Path, args: &[&str]) -> String {
    let out = se(root, args);
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

fn tree(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (name, text) in files {
        let path = dir.path().join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    dir
}

#[test]
fn a_file_changed_during_the_edit_is_not_overwritten() {
    let dir = tree(&[("f", "one\n")]);
    let path = dir.path().join("f");
    let input = Input::open(&path).unwrap();
    fs::write(&path, "written by someone else\n").unwrap();
    let error = files::replace(&path, &input, ".bak", b"edited\n").unwrap_err();
    assert!(format!("{error:#}").contains("changed while"), "{error:#}");
    assert_eq!(fs::read(&path).unwrap(), b"written by someone else\n");
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1, "no leftovers");

    // Replaced by a different file with the same length.
    let input = Input::open(&path).unwrap();
    let other = dir.path().join("other");
    fs::write(&other, "WRITTEN BY SOMEONE ELSE\n").unwrap();
    fs::rename(&other, &path).unwrap();
    assert!(files::replace(&path, &input, "", b"edited\n").is_err());
}

#[test]
fn edits_that_change_nothing_leave_the_file_alone() {
    let dir = tree(&[("f", "one\n")]);
    let before = fs::metadata(dir.path().join("f"))
        .unwrap()
        .modified()
        .unwrap();
    stdout(dir.path(), &["-i=.bak", "s/one/one/", "f"]);
    let after = fs::metadata(dir.path().join("f"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(before, after);
    assert!(!dir.path().join("f.bak").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn attributes_and_acls_survive_an_edit() {
    let dir = tree(&[("f", "one\n")]);
    let run = |program: &str, args: &[&str]| {
        let out = Command::new(program)
            .args(args)
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(out.status.success(), "{program}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    };
    run("/usr/bin/xattr", &["-w", "user.note", "kept", "f"]);
    run("/bin/chmod", &["+a", "everyone deny execute", "f"]);
    run("/bin/chmod", &["640", "f"]);
    let before = run("/bin/ls", &["-le", "f"]);
    assert!(before.contains("deny execute"));
    stdout(dir.path(), &["-i=.bak", "s/one/two/", "f"]);
    for file in ["f", "f.bak"] {
        assert_eq!(run("/usr/bin/xattr", &["-p", "user.note", file]), "kept\n");
        let listing = run("/bin/ls", &["-le", file]);
        assert!(
            listing.contains("deny execute") && listing.starts_with("-rw-r-----"),
            "{listing}"
        );
    }
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), b"two\n");
}

#[cfg(target_os = "linux")]
#[test]
fn attributes_survive_an_edit() {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let dir = tree(&[("f", "one\n")]);
    let path = CString::new(dir.path().join("f").as_os_str().as_bytes()).unwrap();
    // SAFETY: both strings are NUL-terminated and the value is 4 bytes long.
    let status = unsafe {
        libc::setxattr(
            path.as_ptr(),
            c"user.note".as_ptr(),
            b"kept".as_ptr().cast(),
            4,
            0,
        )
    };
    if status != 0 {
        return; // not supported by this filesystem
    }
    stdout(dir.path(), &["-i", "s/one/two/", "f"]);
    let mut value = [0u8; 8];
    // SAFETY: the buffer is valid for its length.
    let length = unsafe {
        libc::getxattr(
            path.as_ptr(),
            c"user.note".as_ptr(),
            value.as_mut_ptr().cast(),
            value.len(),
        )
    };
    assert_eq!(&value[..usize::try_from(length).unwrap()], b"kept");
}

#[cfg(unix)]
#[test]
fn a_file_truncated_while_being_read_is_reported() {
    use std::io::Read;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("big");
    fs::write(&path, "line of text\n".repeat(4 << 20)).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_se"))
        .arg("/line/")
        .arg(&path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    // Once some output has arrived the file is mapped, and the full pipe keeps
    // the program from getting any further.
    let mut out = child.stdout.take().unwrap();
    out.read_exact(&mut [0; 100]).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(0)
        .unwrap();
    std::io::copy(&mut out, &mut std::io::sink()).unwrap();
    let result = child.wait_with_output().unwrap();
    assert_eq!(result.status.code(), Some(2), "{:?}", result.status);
    let message = String::from_utf8(result.stderr).unwrap();
    assert!(message.contains("truncated"), "{message}");
}

#[test]
fn recursion_skips_what_a_search_should_skip() {
    let dir = tree(&[
        (".git/config", "word\n"),
        (".gitignore", "build/\n"),
        (".hidden", "word\n"),
        ("a.txt", "no\nword\n"),
        ("b/c.rs", "word\n"),
        ("b/data", "word\0\n"),
        ("build/out", "word\n"),
    ]);
    let root = dir.path();
    assert_eq!(
        stdout(root, &["-r", "/word/"]),
        "a.txt:2:word\nb/c.rs:1:word\n"
    );
    assert_eq!(stdout(root, &["-r", "/word/", "b"]), "b/c.rs:1:word\n");
    assert_eq!(
        stdout(root, &["-r", "-g", "*.rs", "/word/"]),
        "b/c.rs:1:word\n"
    );
    assert_eq!(
        stdout(root, &["-r", "-g", "!*.rs", "/word/"]),
        "a.txt:2:word\n"
    );
    assert_eq!(
        stdout(root, &["-r", "--no-ignore", "--hidden", "/word/"]),
        ".hidden:1:word\na.txt:2:word\nb/c.rs:1:word\nbuild/out:1:word\n"
    );
    stdout(root, &["-r", "-i", "s/word/WORD/", "."]);
    assert_eq!(fs::read(root.join("b/c.rs")).unwrap(), b"WORD\n");
    assert_eq!(fs::read(root.join("build/out")).unwrap(), b"word\n");
    assert_eq!(fs::read(root.join(".git/config")).unwrap(), b"word\n");
}

#[test]
fn an_empty_walk_does_not_read_standard_input() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(stdout(dir.path(), &["-r", "/x/"]), "");
    assert_eq!(
        se(dir.path(), &["-r", "--exit-status", "/x/"])
            .status
            .code(),
        Some(1)
    );
}

#[test]
fn locations_name_the_line_a_view_starts_on() {
    let dir = tree(&[("f", "a\nfn x {\n  y\n}\nb")]);
    assert_eq!(
        stdout(dir.path(), &["-H", "x/y/ + p", "f"]),
        "f:2:{\n  y\n}\n"
    );
    assert_eq!(stdout(dir.path(), &["-H", "/b/", "f"]).trim_end(), "f:5:b");
}

#[test]
fn parallel_runs_print_in_file_order() {
    let names: Vec<String> = (0..300).map(|n| format!("f{n:03}")).collect();
    let texts: Vec<String> = (0..300)
        .map(|n| format!("n {n}\n").repeat(1 + (n * 37) % 200))
        .collect();
    let files: Vec<(&str, &str)> = names
        .iter()
        .map(String::as_str)
        .zip(texts.iter().map(String::as_str))
        .collect();
    let dir = tree(&files);
    let expected: String = files
        .iter()
        .flat_map(|(name, text)| {
            text.lines()
                .enumerate()
                .map(move |(i, line)| format!("{name}:{}:{line}\n", i + 1))
        })
        .collect();
    assert_eq!(stdout(dir.path(), &["-r", "/n/"]), expected);
    // Counting across files is stateful, so it must not be split up.
    let lines = expected.lines().count();
    assert_eq!(
        stdout(dir.path(), &["-r", r"x/.*\n?/ @{ END { print NR } }"]),
        format!("{lines}\n")
    );
}

#[test]
fn unreadable_files_are_reported_and_the_rest_processed() {
    let dir = tree(&[("a", "x\n"), ("b", "x\n")]);
    let out = se(dir.path(), &["--diff", "s/x/y/", "a", "missing", "b"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing"));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).matches("+y").count(),
        2
    );
}

/// `git apply` is an independent judge of whether a diff is well formed.
#[test]
fn diffs_apply_with_git() {
    if Command::new("git").arg("--version").output().is_err() {
        return;
    }
    let long: String = (1..=40).map(|n| format!("line {n}\n")).collect();
    let cases = [
        (long.as_str(), "s/line 1$/first/ "),
        (long.as_str(), r"x/line (3|9|10|30)\n/ c//"),
        (long.as_str(), r"s/(line 20)\n/$1\nnew\nlines\n/"),
        (long.as_str(), r"s/line 5\nline 6/joined/"),
        (long.as_str(), "s/line 40/last/"),
        ("no newline", "s/no/still no/"),
        ("no newline", r"s/newline/newline\n/"),
        ("newline\n", r"s/newline\n/none/"),
        ("a\nb\n", "c//"),
        ("a\nb", r"s/\nb//"),
        ("tab\tand é\r\nx\r\n", r"s/\r\n/\n/g"),
    ];
    for (text, program) in cases {
        let dir = tree(&[("odd name \"é", text)]);
        let diff = stdout(dir.path(), &["--diff", program, "odd name \"é"]);
        fs::write(dir.path().join("patch"), &diff).unwrap();
        let out = Command::new("git")
            .args(["apply", "patch"])
            .env("GIT_CEILING_DIRECTORIES", dir.path().parent().unwrap())
            .current_dir(dir.path())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{program}\n{diff}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let expected = se_rs::run(program, text.as_bytes()).unwrap();
        // An emptied file is one with no lines, not a deleted one.
        let patched = fs::read(dir.path().join("odd name \"é")).unwrap_or_default();
        assert_eq!(patched, expected, "{program}\n{diff}");
    }
}

#[test]
fn walks_are_sorted_and_name_files_given_directly() {
    let dir = tree(&[("b", ""), ("a/z", ""), ("a/b", "")]);
    let found = Walk::default()
        .files(dir.path(), |e| panic!("{e}"))
        .unwrap();
    assert!(found.is_sorted() && found.len() == 3 && found.iter().all(|t| t.discovered));
    let direct = dir.path().join("b");
    let found = Walk::default().files(&direct, |e| panic!("{e}")).unwrap();
    assert_eq!(
        found,
        [Target {
            path: direct,
            discovered: false
        }]
    );
}

#[test]
fn a_file_named_twice_is_edited_twice() {
    let dir = tree(&[("f", "a"), ("d/g", "a")]);
    for _ in 0..20 {
        fs::write(dir.path().join("f"), "a").unwrap();
        stdout(dir.path(), &["-i", "s/a/aa/", "f", "d/../f", "f"]);
        assert_eq!(fs::read(dir.path().join("f")).unwrap(), b"aaaa");
    }
}
