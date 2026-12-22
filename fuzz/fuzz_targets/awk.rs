//! Any text as an awk action over lines: it must end in output or an error.
#![no_main]
use libfuzzer_sys::fuzz_target;
use se_rs::{Options, run_with};

fuzz_target!(|data: &[u8]| {
    let split = data.iter().position(|&b| b == 0).unwrap_or(data.len());
    let Ok(action) = std::str::from_utf8(&data[..split]) else {
        return;
    };
    let options = Options {
        step_limit: Some(2_000),
        ..Options::default()
    };
    let program = format!("x/.*\\n?/ @{{ {action} }}");
    let _ = run_with(&program, data.get(split + 1..).unwrap_or_default(), &options, true);
});
