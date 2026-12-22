//! Randomized tests of properties that must hold for every program and input.
//!
//! Runs are deterministic. `SE_FUZZ_ITERS` multiplies the work for a longer
//! run, and `SE_FUZZ_SEED` moves it to fresh cases. The coverage-guided
//! counterparts are in `fuzz/`.

use se_rs::testing::{self, Rng};
use se_rs::{Options, run, run_with};

fn for_each_case(cases: u64, mut check: impl FnMut(&mut Rng)) {
    let setting = |name| std::env::var(name).ok().and_then(|v| v.parse::<u64>().ok());
    let scale = setting("SE_FUZZ_ITERS").unwrap_or(1);
    let base = setting("SE_FUZZ_SEED").unwrap_or(0) << 32;
    for seed in 0..cases * scale {
        check(&mut Rng::new(base + seed));
    }
}

fn options() -> Options {
    Options {
        step_limit: Some(20_000),
        ..Options::default()
    }
}

fn show(bytes: &[u8]) -> String {
    bytes.escape_ascii().to_string()
}

/// Any program on any input ends in output or an error: never a panic.
#[test]
fn arbitrary_programs_never_panic() {
    for_each_case(1000, |rng| {
        let program = testing::program(rng);
        let input = testing::input(rng);
        let _ = run_with(&program, &input, &options(), true);
    });
}

/// Programs damaged at random exercise the error paths of the parsers.
#[test]
fn damaged_programs_never_panic() {
    for_each_case(1000, |rng| {
        let mut program: Vec<char> = testing::program(rng).chars().collect();
        for _ in 0..1 + rng.below(4) {
            let at = rng.below(program.len());
            match rng.below(3) {
                0 if !program.is_empty() => drop(program.remove(at)),
                1 => program.truncate(at),
                _ => program.insert(
                    at,
                    rng.pick(&["{", "}", "/", "\\", "(", "é", "\0", "@", "\n", "9"])
                        .chars()
                        .next()
                        .unwrap(),
                ),
            }
        }
        let program: String = program.into_iter().collect();
        let _ = run_with(&program, &testing::input(rng), &options(), true);
    });
}

/// The optimizer changes speed, never results.
#[test]
fn optimized_and_plain_pipelines_agree() {
    let mut succeeded = 0;
    for_each_case(2_000, |rng| {
        let program = testing::program(rng);
        let input = testing::input(rng);
        let fast = run_with(&program, &input, &options(), true);
        let plain = run_with(&program, &input, &options(), false);
        match (fast, plain) {
            (Ok(fast), Ok(plain)) => {
                succeeded += 1;
                assert_eq!(
                    show(&fast),
                    show(&plain),
                    "program {program:?}, input \"{}\"",
                    show(&input)
                );
            }
            (Err(_), Err(_)) => {}
            (fast, plain) => panic!(
                "program {program:?}, input \"{}\": optimized {fast:?}, plain {plain:?}",
                show(&input)
            ),
        }
    });
    // Guard against a generator that only produces rejected programs.
    assert!(succeeded > 500, "only {succeeded} programs ran");
}

/// `x/.*\n?/ p` rebuilds the input, adding only a missing final newline.
#[test]
fn printing_every_line_is_the_identity() {
    for_each_case(500, |rng| {
        let mut input = testing::input(rng);
        let output = run(r"x/.*\n?/ p", &input).unwrap();
        if !input.is_empty() && !input.ends_with(b"\n") {
            input.push(b'\n');
        }
        assert_eq!(show(&output), show(&input));
    });
}

/// `g` and `v` split the lines between them without loss or overlap.
#[test]
fn filters_partition_the_lines() {
    for_each_case(500, |rng| {
        let input = testing::input(rng);
        let re = testing::regex(rng);
        let count = |op: &str| {
            let program = format!(r"x/.*\n?/ {op}/{re}/ @{{ n++ END {{ print n + 0 }} }}");
            let output = run(&program, &input).unwrap();
            String::from_utf8(output)
                .unwrap()
                .trim()
                .parse::<usize>()
                .unwrap()
        };
        let lines = input.split_inclusive(|&b| b == b'\n').count();
        assert_eq!(count("g") + count("v"), lines, "/{re}/ on {}", show(&input));
    });
}

/// Replacing each match with itself changes nothing.
#[test]
fn substituting_the_match_is_the_identity() {
    for_each_case(700, |rng| {
        let input = testing::input(rng);
        let re = testing::regex(rng);
        let flags = rng.pick(&["", "g", "i", "2", "2g"]);
        for program in [
            format!("s/{re}/$0/{flags}"),
            format!(r"x/.*\n?/ {{ s/{re}/$0/{flags} }}"),
        ] {
            let output = run(&program, &input).unwrap();
            assert_eq!(show(&output), show(&input), "{program}");
        }
    });
}

/// `{ s/a/b/ s/c/d/ }` equals running the two substitutions one after another.
#[test]
fn chained_substitutions_equal_separate_runs() {
    for_each_case(700, |rng| {
        let input = testing::input(rng);
        let mut step = || {
            format!(
                "s/{}/{}/{}",
                testing::regex(rng),
                rng.pick(&["", "X", "<$0>", "ab", "\\n"]),
                rng.pick(&["", "g", "2"])
            )
        };
        let steps = [step(), step(), step()];
        let chained = run(&format!("{{ {} }}", steps.join(" ")), &input).unwrap();
        let separate = steps
            .iter()
            .fold(input.clone(), |text, s| run(s, &text).unwrap());
        assert_eq!(
            show(&chained),
            show(&separate),
            "{steps:?} on \"{}\"",
            show(&input)
        );
    });
}

/// `-i` and standard output take different paths but must write the same text.
#[test]
fn in_place_and_streamed_results_agree() {
    for_each_case(700, |rng| {
        let input = testing::input(rng);
        let program = format!(
            "s/{}/{}/{}",
            testing::regex(rng),
            rng.pick(&["", "X", "<$0>", r"\U$0"]),
            rng.pick(&["", "g", "2", "2g"])
        );
        let sink = Box::new(std::io::sink());
        let mut session = se_rs::Session::new(&program, &options(), sink).unwrap();
        let edited = session.edit(&input, b"").unwrap();
        let streamed = run(&program, &input).unwrap();
        assert_eq!(
            show(edited.as_deref().unwrap_or(&input)),
            show(&streamed),
            "{program}"
        );
    });
}

/// `=` reports offsets that slice the original input to what `p` prints.
#[test]
fn offsets_address_the_printed_text() {
    for_each_case(500, |rng| {
        let input = testing::input(rng);
        let re = testing::regex(rng);
        let printed = run(&format!("x/{re}/ p"), &input).unwrap();
        let offsets = run(&format!("x/{re}/ ="), &input).unwrap();
        let mut expected = Vec::new();
        for line in String::from_utf8(offsets).unwrap().lines() {
            let n: Vec<usize> = line.split(',').map(|n| n.parse().unwrap()).collect();
            assert_eq!(n[1] - n[0], n[2]);
            expected.extend_from_slice(&input[n[0]..n[1]]);
            if !expected.ends_with(b"\n") || n[2] == 0 {
                expected.push(b'\n');
            }
        }
        assert_eq!(show(&printed), show(&expected), "/{re}/");
    });
}

/// A diff, applied by a reader that knows nothing of edits, gives the document
/// that the same edits produce.
#[test]
fn diffs_reproduce_the_edited_document() {
    for_each_case(3000, |rng| {
        let program = testing::program(rng);
        let input = testing::input(rng);
        let sink = Box::new(std::io::sink());
        let Ok(mut session) = se_rs::Session::new(&program, &options(), sink) else {
            return;
        };
        if session.begin().is_err() {
            return;
        }
        if let Ok(Some(plan)) = session.plan(&input, b"f") {
            let patched = apply_diff(&input, &plan.diff);
            assert_eq!(
                show(&patched),
                show(&plan.edited),
                "program {program:?} on {}\n{}",
                show(&input),
                show(&plan.diff)
            );
        }
    });
}

fn apply_diff(input: &[u8], diff: &[u8]) -> Vec<u8> {
    let old: Vec<&[u8]> = input.split_inclusive(|&b| b == b'\n').collect();
    let mut out: Vec<u8> = Vec::new();
    let mut at = 0;
    let mut lines = diff.split_inclusive(|&b| b == b'\n').peekable();
    while let Some(line) = lines.next() {
        if line.starts_with(b"--- ") && at == 0 && out.is_empty()
            || line.starts_with(b"+++ ") && at == 0 && out.is_empty()
        {
            continue;
        }
        let (mark, mut text) = (line[0], &line[1..]);
        if lines.peek().is_some_and(|next| next.starts_with(b"\\")) {
            text = text.strip_suffix(b"\n").unwrap();
        }
        match mark {
            b'@' => {
                // "@@ -start,count +start,count @@"; an empty range names the
                // line before it.
                let header = std::str::from_utf8(line).unwrap();
                let range = header.split([' ']).nth(1).unwrap().trim_start_matches('-');
                let (start, count) = range.split_once(',').unwrap_or((range, "1"));
                let start: usize = start.parse().unwrap();
                let start = if count == "0" { start } else { start - 1 };
                assert!(start >= at, "hunks out of order");
                out.extend(old[at..start].concat());
                at = start;
            }
            b' ' | b'-' => {
                assert_eq!(show(old[at]), show(text));
                at += 1;
                if mark == b' ' {
                    out.extend(text);
                }
            }
            b'+' => out.extend(text),
            b'\\' => {}
            _ => panic!("unexpected line {}", show(line)),
        }
    }
    out.extend(old[at..].concat());
    out
}
