//! Any text as a program: it must never panic, and the optimizer must not
//! change what it does. The bytes before the first NUL are the program, the
//! rest is the input.
#![no_main]
use libfuzzer_sys::fuzz_target;
use se_rs::{Options, run_with};

fuzz_target!(|data: &[u8]| {
    let split = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let Ok(program) = std::str::from_utf8(&data[..split]) else {
        return;
    };
    // `srand()` reads the clock, so two runs may differ.
    let deterministic = !program.contains("srand");
    let input = data.get(split + 1..).unwrap_or_default();
    let options = Options {
        step_limit: Some(2_000),
        ..Options::default()
    };
    let fast = run_with(program, input, &options, true);
    let plain = run_with(program, input, &options, false);
    if deterministic {
        assert_eq!(fast.ok(), plain.ok(), "{program:?}");
    }
});
